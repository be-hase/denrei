# 04. Transport

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md), [0010](../adr/0010-mac-app-runs-the-daemon.md), [0011](../adr/0011-official-builds-and-push-gateway.md), [0012](../adr/0012-webrtc-with-str0m.md)

Devices and the daemon exchange **frames**. A frame carries either a channel handshake message or an encrypted record ([05-protocol](05-protocol.md), [06-security](06-security.md)). Frames travel only over direct paths between the device and the Mac:

1. **Local**: a TCP connection on the same network. The device finds the daemon with Bonjour. This covers Personal Hotspot and a shared Wi-Fi.
2. **Internet**: a WebRTC data channel, set up with ICE and STUN. The two sides exchange their connection details as push notifications through the push gateway.

No server carries frames. There is no relay and no TURN. When neither path works, the device can't reach the Mac, and the app says so ([Choosing a path](#choosing-a-path)).

The channel's encryption doesn't depend on the path. Every path carries the same handshake and records.

## Local path

### Discovery

- The daemon listens on TCP, on all interfaces, on a port the system chooses (configurable). It listens on the same port again after a restart when that port is free. It registers the Bonjour service `_denrei._tcp` with the system's mDNS responder.
- The service instance name is a **tag** that only paired devices can recognize:
  - Paired devices: `tag = base32(HMAC-SHA-256(discovery_key, "denrei-local/1" || day)[0..10])`, where `day` is the number of days since 1970-01-01 in UTC, as a decimal string. `discovery_key` is a random 32-byte secret of the host, which devices receive at pairing and in `welcome` ([05-protocol](05-protocol.md#hello)). The daemon announces today's tag, and also yesterday's for the first hour of the day, so devices with a slightly wrong clock still find it. A device looks for today's and yesterday's tags.
  - While a pairing ticket is open: `tag = base32(HMAC-SHA-256(T, "denrei-local-pair/1")[0..10])`. It is announced until the ticket closes.
- The TXT record is `v=1`, nothing else.
- A tag that another service already uses is not renamed (a renamed tag is no tag): the daemon drops it, logs it, and tries again a minute later. Devices then find the host over the internet path.
- The tag hides only which denrei host this is. The Mac's host name in the service's target record and its IP address are visible on the network as for any Bonjour service. Anyone on the network can copy a tag and announce it.
- **Discovery is a hint.** A device treats a discovered service as a candidate: when the TCP connection or the handshake fails, it tries the next candidate and then the internet path. Only the handshake authenticates the host.
- When a device is revoked, the daemon replaces `discovery_key`, with a higher epoch. Connected devices get the new key at once (`host`, [05-protocol](05-protocol.md#hello)); others as a quiet `host.address` push and in their next `welcome`. A device keeps the key with the highest epoch it has received, whatever order the messages arrive in ([05-protocol](05-protocol.md#hello)). Until then they find the host at its last known address (below) or over the internet path.
- A device remembers the last address (IP address and port) at which it reached the host, and tries it when no tag answers. Only the handshake authenticates the host there too.
- On iOS, the app declares `_denrei._tcp` in `NSBonjourServices` and a purpose string in `NSLocalNetworkUsageDescription`, and asks for local network access the first time it looks for a host. On macOS, the Mac app may need the same permission to advertise and accept connections; it asks at first start, and `denrei doctor` reports a refusal.
- With Personal Hotspot, the Mac joins the iPhone's network and Bonjour usually works on it as on any Wi-Fi ([Q16](../open-questions.md)). Some Wi-Fi networks (public ones, many offices) isolate their clients; there the local path fails and the internet path is used.

### Framing

Each frame is `u32 length (big-endian) || payload`, with a payload of at most 512 KiB. A connection carries one channel. The first frame from the device is the handshake's `m1` ([06-security](06-security.md#channel-handshake)), or `r1` to resume a channel on this connection ([06-security](06-security.md#channel-resumption)); after an `abort` that answers `r1`, it may be `m1`.

### Limits

- At most 16 connections that haven't finished the handshake, each with 5 s to do so. Further connections are closed at once. A channel resumption counts as a handshake until `r3` is verified.
- A pairing handshake is accepted only while a ticket is open. The ticket is used up only when a handshake proves knowledge of `T` (a valid `m3`), so a connection that fails before that doesn't block the real device.
- Keepalive: when a side has sent nothing for 20 s, it sends an empty record (an acknowledgement). A side that hears nothing for 45 s closes the connection (the channel itself can still be resumed, [06-security](06-security.md#channel-resumption)). A device whose records wait because the transport's send queue is filling up does the same when the transport writes nothing for 45 s.

## Internet path

### ICE

- Each attempt is one str0m session on each side, set up through str0m's direct API, with no SDP ([ADR-0012](../adr/0012-webrtc-with-str0m.md)). Both sides run the same code, [`denrei-rtc`](#denrei-rtc).
  - **ICE roles.** The device starts as the ICE controlling agent and the daemon as the controlled one.
  - **DTLS and SCTP roles.** These are set apart from the ICE roles, by the attempt's direction. The device is the DTLS client (it starts DTLS as the active side) and the SCTP client. The daemon is the DTLS and SCTP server. When ICE resolves a role conflict and switches an agent's ICE role (RFC 8445, 7.3.1.1), the DTLS and SCTP roles stay as they are. Besides the test with complementary roles, a test starts both sides as controlling and checks that the channel still opens, with the device as the DTLS and SCTP client.
  - The session has one data channel, `denrei/1`, negotiated out of band with SCTP stream id 0, reliable and ordered. Neither side opens it in band.
  - **SCTP limits.** Both are 65536 bytes, on both sides. The receive limit is set explicitly (`RtcConfig::set_sctp_max_message_size(65536)`). The send limit is the value the direct API applies when no SDP names the peer's limit, which is 65536 in the pinned str0m. A test asserts it, and SCTP refuses a larger message without sending it.
  - **Randomness.** Each attempt's ICE username fragment and password are generated by `denrei-rtc` from the operating system's random source and set explicitly; str0m's defaults are never used. The gatherer's STUN transaction ids come from the same source, and so do str0m's own random values (its ICE transaction ids and role tie-breaker), through the vendored patch ([ADR-0012](../adr/0012-webrtc-with-str0m.md)). The checks don't depend on unpredictable transaction ids anyway: every ICE check and response carries `MESSAGE-INTEGRITY` keyed by the attempt's password, so a predicted id can't produce a response that str0m accepts.
  - Each attempt generates a fresh, self-signed ECDSA P-256 certificate on each side. The SHA-256 fingerprint of the peer's certificate must equal the one in the peer's signaling message, or the attempt fails. The check is never turned off.
  - **ICE before DTLS.** ICE checks use the attempt's credentials from the signed, sealed messages (STUN short-term credentials with `MESSAGE-INTEGRITY`). str0m answers only checks that carry them. DTLS is sent only on a nominated pair whose checks succeeded both ways, and str0m does this on its own. Because str0m matches a Binding response by transaction id and integrity alone, `denrei-rtc` also checks the response's addresses before str0m sees it, and lets DTLS in only from addresses that completed an authenticated check (see Bounds). Together, neither side sends DTLS or data to an address that hasn't answered an authenticated check from that address, or takes DTLS from one.
- ICE servers: `stun:stun.cloudflare.com:3478` by default, configurable on both sides (an empty list leaves only host candidates). There is no TURN.
- Candidates are not trickled: each side gathers for at most 2 s, then sends all of them in one push. This keeps an attempt at two pushes.
- Both ends are denrei, so the signaling messages don't carry SDP. They carry only what differs between attempts: the ICE username fragment and password, the DTLS certificate fingerprint (SHA-256) and the candidates, in a compact form ([05-protocol](05-protocol.md#signaling-messages)). Each side applies the peer's values directly to its session. Candidates carry IP addresses; host candidates are never hidden behind mDNS names. The fingerprints are inside the signed, sealed messages, so the data channel is bound to the identities of both sides. The channel handshake runs on top as usual.
- **Candidate classes.** These rules keep a signaling message from turning either side into a source of traffic toward addresses on its own network, or toward anyone else.
  - **Signaled candidates** are server-reflexive candidates, and host candidates whose address is global unicast. A candidate is never signaled with an address that is private (10/8, 172.16/12, 192.168/16) or unique local (fc00::/7), loopback, link-local, shared address space (100.64/10, as carriers use for their NAT), multicast, broadcast, unspecified, or in another special-purpose range: any block of IANA's IPv4 and IPv6 Special-Purpose Address Registries, whatever the registry's "Globally Reachable" column says. The reachable blocks hold anycast service addresses (PCP, TURN, AS112, AMT), never a host's own address, so a candidate there is never a real peer. A device and a Mac on the same network use the local path; the internet path never pairs their private addresses.
  - **Received candidates.** Each side checks the candidates it receives against the same classes and drops the others before passing any to str0m. It takes at most 8, in the order received, and stops adding them once the attempt would have more than 16 candidate pairs.
  - **Peer-reflexive candidates** are accepted only as str0m learns them, from the source address of an authenticated check. The answer to such a check goes back to the address that sent it.
  - **Destinations outside the signaled classes.** `denrei-rtc` sends a datagram to such an address (for example on the same LAN) only if that address has sent this attempt an authenticated Binding request, that is, only to a peer-reflexive address. Other datagrams to such addresses are dropped.
  - **Bounds.** `denrei-rtc` enforces these itself, at the datagram layer below str0m, rather than trusting candidate admission alone: it sees every datagram str0m emits before it is sent. Each bound has its own tests.
    - **Pacing.** str0m's check pacing is set explicitly to its defaults: retransmits after 250 ms, doubling up to 3 s, and at most 9 retransmits. A pair that never answers therefore costs at most 10 Binding requests before it fails.
    - **Pairs.** Per attempt, `denrei-rtc` counts the distinct (local socket, remote address) tuples that str0m's transmits use, peer-reflexive ones included. A transmit that would make a 17th is dropped, and the attempt closes with `protocol`.
    - **Outbound budget.** Each instance keeps a rolling budget per destination IP address, across all its attempts. It covers every outgoing datagram, including Binding responses, not only requests: at most 1,280 datagrams toward any one address in any 60 s, about 130 KB of STUN. The window slides exactly: the budget keeps the send time of each datagram it counted in the last minute, read from the clock as the datagram goes out, so no burst at a window's edge can double it. Datagrams beyond it are dropped silently, as if lost. The budget holds however attempts come and go. Once an attempt's channel is open, its DTLS records (datagrams whose first byte is 20 to 63) are outside this budget: str0m sends DTLS only on a pair it nominated after authenticated checks, so the exemption follows a renomination by itself, and the traffic is bounded by SCTP. STUN datagrams always stay under the budget, before and after open.
    - **Tuple check.** For each Binding request str0m sends, `denrei-rtc` records the transaction id with the destination address and the socket. A Binding response whose source address isn't that destination, or that arrives on another socket, is dropped before it reaches str0m (RFC 8445, 7.2.5.2.1).
    - **DTLS sources.** A received STUN message reaches str0m only if str0m's ICE agent accepts it (`Rtc::accepts`). `accepts` takes any STUN from the nominated remote address without checking it, so `denrei-rtc` checks the message itself before it validates anything: a Binding request must carry a valid `MESSAGE-INTEGRITY` keyed by the attempt's own password, a Binding success response one keyed by the peer's, and either must end with a valid `FINGERPRINT`. Only such a message validates its (socket, source address) tuple. Every other datagram, DTLS included, reaches str0m only from a validated tuple, and is dropped silently otherwise. Until the handshake ends, DTLS alerts are plaintext and unauthenticated, so without this any host that can reach a socket could end a pending attempt with one.
- **Messages.** The data channel carries frame payloads without the TCP length prefix. A frame is split into messages of `u8 flags || bytes`, each at most 65536 bytes with the flags byte included.
  - Flag bit 0 means more messages of this frame follow. Bit 1 marks the first message of a frame. The other bits are zero.
  - A sender sends the messages of one frame before starting the next.
  - The receiver reassembles one frame at a time and rejects frames above 512 KiB. Any of the following closes the attempt with `protocol`: a message without bit 1 while no frame is under way, a message with bit 1 while one is (another frame interleaved into it), a set reserved bit, or a frame left unfinished for 10 s.
  - The data channel's send buffer is bounded like the local connection's ([Sending](#denrei-rtc)).
- The daemon asks the Mac's router for a port mapping, and signals the mapped address ([Port mapping](#port-mapping)).

### Port mapping

A Mac behind a home router's NAT is reachable from the internet only through a mapping the router keeps open. A STUN server's answer shows the mapping the router made for one destination, and a router whose mappings depend on the destination doesn't let the device's packets in through it. So the daemon also asks the router itself for a mapping, with PCP (RFC 6887), or NAT-PMP (RFC 6886) for a router that only knows that ([Q15](../open-questions.md)).

- **When.** It is on by default on the daemon, and `[transport] port_mapping = false` turns it off. The device's `denrei-rtc` doesn't ask (its configuration leaves it off). An attempt asks for one socket: its IPv4 socket whose address is the default route's and private (10/8, 172.16/12, 192.168/16), when the default gateway's address is private too. Nothing is asked otherwise, so a Mac with a global address, or on a network whose gateway isn't a private address, sends nothing.
- **Requests.** They go from that socket to the gateway's port 5351, so the answers come back on it and the mapping is for that socket's own address and port. Each request but the final delete counts against the outbound budget ([Bounds](#ice)). A request that can't be sent counts as lost: it says nothing about the socket, whose health ICE's own sends judge. The default gateway is read from the routing table (a routing socket on macOS and iOS) on a thread of its own, so the instance's worker never waits for it; gathering waits for the answer like for a mapping.
  - PCP: a `MAP` request for UDP from the socket's address and port, suggesting the same external port and any external address, for 7200 s, with a 12-byte nonce from the operating system's random source.
  - A router that answers PCP with `UNSUPP_VERSION`, or with NAT-PMP's "unsupported version" (result 1, with opcode 0 or 128, or 129 as some routers send), is asked again at once with NAT-PMP: the external address request and the UDP mapping request. The mapping holds once both are answered.
  - An answer counts only if it comes from the gateway's port 5351 on that socket, and (PCP) is a whole MAP response (a multiple of 4 bytes, at most 1100) with the request's nonce, protocol and internal port, or (NAT-PMP) carries the request's internal port. A refusal, a zero port or lifetime, or a PCP address that isn't IPv4 means no mapping. Other datagrams from the gateway go on as any other datagram would.
  - A request is sent again after 250 ms and 500 ms; with no answer 1 s after the third, the router counts as not mapping.
- **Signaling.** Gathering waits for a mapping still being asked for, within its 2 s limit. The mapped address is signaled as a server-reflexive candidate whose base is the socket, ahead of the STUN server's mapping when the two differ, since it holds for any peer. It goes through the [candidate classes](#ice) like any other: a router that is itself behind a carrier's NAT maps to a shared address (100.64/10), which isn't signaled. A mapping that only comes after gathering ended isn't signaled, and a gateway found only after the limit isn't asked. When the mapping lapses, or the router maps the socket to another address, the old address leaves str0m's candidates (unless the STUN server reported the same one).
- **Renewal.** A first grant shorter than 60 s isn't used. A mapping is renewed at half the lifetime the router granted (a renewal's grant too, however short, though at least 1 s after its answer), asking for the external address and port it granted. The lifetime counts from the answer that granted it: with NAT-PMP, the mapping request's answer, whenever the external address's comes (a grant that has lapsed by then isn't used). A NAT-PMP renewal needs only the mapping request's answer: the external address last answered stands until another usable one comes, and a failed address answer is ignored. A renewal that isn't answered is tried again after half the time left, at least 4 s and at most 30 s later, until the mapping expires at the end of the lifetime granted. A refused renewal leaves the mapping as it is until then, and it isn't asked for again; a late grant answering an earlier request doesn't change that.
- **Deletion.** When the attempt closes, the instance's shutdown included, the mapping is deleted with a request for lifetime 0 (with no suggested external address or port). This goes out whenever a request was sent, answered or not, since an answer can be lost after the router mapped. A socket dropped after errors can't send it, so its mapping lapses at the end of its lifetime.
- **Status.** An open attempt's path shows the mapping: `host 192.168.1.20:50000 (mapped 203.0.113.7:50000) -> srflx ...`.
- **UPnP IGD** isn't used. It takes SSDP multicast discovery, then HTTP and SOAP toward a URL the answering device chooses, which is a larger surface than the two fixed-format UDP exchanges, for routers that mostly also speak NAT-PMP or PCP.
- **Tests** never ask the real router: a fake PCP and NAT-PMP server on loopback stands in for it, and the end-to-end scripts turn port mapping off.

### Signaling

```
device                         gateway               Mac app ─ daemon
  │ gather candidates (≤ 2 s)
  │ rtc.offer, sealed to the host ──▶ push "sealed" ──▶ hands it to the daemon
  │                                                     the daemon checks it, gathers (≤ 2 s)
  │ ◀── push "sealed" ◀── rtc.answer, sealed to the device
  │ ICE checks, DTLS, data channel "denrei/1" opens
  │ channel handshake (m1, m2, m3) on the data channel ──────────────▶
```

- The offer and the answer are sealed messages ([06-security](06-security.md#sealed-messages)), with the contents described in [05-protocol](05-protocol.md#signaling-messages). Each attempt has a random 16-byte `attempt` id and an expiry 60 s ahead. The daemon ignores offers that are expired, already seen, or from a device that isn't paired.
- The daemon answers at most 4 offers per device per minute, and keeps at most 8 attempts open at once. The device keeps at most 8 attempts open too. A repeated offer counts against the first limit, and offers beyond it are dropped without an answer; an offer beyond the second gets `rtc.reject` with `busy`.
- **Attempt binding.** Each side keys an attempt by the authenticated peer, the mode and the attempt id. The peer is the device that signed the offer, or for a `pair.offer` the device named by its `sign_key`. The mode is `device` or `pairing`.
  - The remote `ice` is applied exactly once.
  - **Repeated offers.** A later offer for the same attempt, with a new message `id` and the same `ice`, gets the cached answer again. The cached answer goes out as a new message with a fresh `id` and the original `expires`, and the attempt keeps its sockets, credentials and deadline. A later offer with a different `ice` is dropped. An answer the gateway refuses doesn't end the attempt: it lives until its deadline, so a repeated offer (which may carry a newer `reply`) can still get the answer.
  - **Answers.** The device applies an `rtc.answer` only if it is signed by the pinned host (during pairing, the host key from the QR code) and names an attempt the device has pending, in that attempt's mode. Other answers are dropped.
  - On the data channel, `m1` must match the attempt. In device mode, its `device_id` must be the offer's device, still paired in the enrollment the offer was taken in (a later pairing with the same key doesn't inherit the attempt). In pairing mode, the pairing handshake must use the `pair.offer`'s keys. Otherwise the attempt closes. A device-mode attempt may carry `r1` instead, to resume a channel of the offer's device in that same enrollment ([06-security](06-security.md#channel-resumption)); a pairing attempt can't.
  - Revoking a device closes its open and pending attempts. A pending one (its channel not open yet) gets `rtc.reject` with `revoked`, at the address its offer was answered with: the revocation drops the device's addresses, so this is the last push the device gets.
  - Attempt ids that are done (opened, failed or closed) are kept until their expiry, and messages for them are dropped.
  - **Retries.** While no answer has come and the attempt's deadline holds, the device retries by sending the same attempt again: the same attempt id and `ice`, with a new message `id`. Once the attempt has failed or its deadline has passed, a retry is a new attempt. For pairing over the internet, any new attempt also needs a new ticket, whether or not the old one is still open ([05-protocol](05-protocol.md#signaling-messages)), so there is a single rule.
  - **The winner** is the first channel to finish its handshake, on either path ([Choosing a path](#choosing-a-path)). Once one does, the device closes its other attempts to that host. Opening a data channel alone decides nothing. A resumption is decided by the host's `r4`.
  - **Pairing** shares one ticket between the paths, and only the daemon knows which path's `m3` consumed it: the other path's handshake then fails at the daemon. So in pairing mode the device keeps its other attempts until the daemon's first authenticated record arrives on the finished channel (the acknowledgement of `pair`, sent within about 1 s, or `paired`), which proves the daemon awarded the ticket to that path. In device mode nothing is shared, and the end of the handshake decides.
- **Deadlines.** Each attempt has one deadline on the monotonic clock: `open_by`, by which its data channel must open.
  - **Wall clock.** The wall-clock `expires` of a signaling message is converted to the monotonic clock once, by the caller, when the message is created or received: `now + (expires - wall clock now)`, capped at 60 s. `denrei-rtc` takes deadlines only as relative times.
  - On the device, `open_by` is the attempt's expiry, and when the answer arrives it becomes the earlier of that and 10 s after the answer. An answer that arrives with less than 3 s left before the expiry isn't applied: the device closes that attempt and starts a new one.
  - On the daemon, `open_by` is the offer's expiry, at most 60 s after the offer arrives.
  - **Keepalive.** While the device waits for the answer, `denrei-rtc` refreshes every server-reflexive mapping it advertised. Every 10 s it sends a STUN Binding request through the same socket, to the same STUN server address, that produced the mapping.
  - After the channel opens, the daemon gives the handshake the same deadline as on the local path ([Limits](#limits)). It must finish within 5 s of `open`, so a peer that opens the data channel and sends nothing gives up its attempt's slot.
- **Push delivery is best effort.** APNs may delay or drop a push, so the internet path is best effort too. The timeouts here are starting values, to be tuned from measurements ([Q14](../open-questions.md)).
- While the device has no answer, it shows "Connecting…". After 15 s without an answer, it reports that the Mac didn't answer (the Mac app isn't running, the Mac is asleep or offline, or a push was delayed) and retries with backoff; a late answer to an earlier attempt that is still open is used, within the deadlines above. After an answer, if the channel doesn't open by `open_by`, it reports that this network can't connect directly, and suggests Personal Hotspot or the same Wi-Fi.

### denrei-rtc

The internet path is implemented once, in the Rust crate `denrei-rtc` in the daemon workspace ([ADR-0012](../adr/0012-webrtc-with-str0m.md)). The daemon uses it as a crate. The iOS app links it as a static library behind a C ABI, and DenreiKit wraps each open attempt as a `FrameTransport`. `denrei-rtc` owns everything below frames: the UDP sockets, candidate gathering, str0m, fragmentation and the attempt timers. The callers own signaling (sealing, pushes, attempt binding and the limits in [Signaling](#signaling)) and the channel on top.

**API.** Its unit is an attempt, and it carries frames, not datagrams:

| Call | What it does |
| --- | --- |
| `begin(role, open_within)` | Starts an attempt as `device` or `host`, and returns its handle at once, before any event for it. It binds the attempt's sockets and starts gathering. `open_within` is relative; `denrei-rtc` turns it into the attempt's `open_by` once, on the monotonic clock, when the call is made. The attempt closes with `not_connected` if its channel isn't open by then |
| `apply_remote(attempt, ice, open_within)` | Refuses an `ice` that breaks the limits in [05-protocol](05-protocol.md#signaling-messages). Otherwise it sets the peer's credentials, fingerprint and candidates (filtered as in [ICE](#ice)), and starts ICE, DTLS and SCTP. `open_within` is converted in the same way, and can only make `open_by` earlier. A second call for the same attempt is refused. The daemon applies an offer's `ice` as soon as it begins the attempt, before its own gathering ends |
| `send(attempt, frame)` | Queues one frame payload (at most 512 KiB) on an open attempt. A frame that doesn't fit the send queue closes the attempt, as on the local path |
| `consumed(attempt, n)` | Tells `denrei-rtc` that the caller has taken the next `n` frames delivered on the attempt (see Sending) |
| `close(attempt)` | Closes the attempt and its sockets |

| Event | Meaning |
| --- | --- |
| `gathered(ice)` | Gathering has ended. `ice` is the compact object for the offer or answer ([05-protocol](05-protocol.md#signaling-messages)), as JSON |
| `open(path)` | The data channel is open. `path` names the selected candidate pair (types and addresses), for status and diagnostics |
| `frame(bytes)` | One reassembled frame payload, in order |
| `written(n)` | The first `n` frames queued on the attempt have been handed to SCTP whole. The callers' `flush` waits on it. A frame SCTP took is reported before a `closed` that follows in the same step |
| `closed(reason)` | The attempt ended. Nothing follows for it |

Reasons:
- `not_connected`: `open_by` passed before the channel opened. The detail says whether any candidate pair answered, whether a pair answered and DTLS or SCTP didn't finish, or whether the two sides had no address family in common.
- `fingerprint`: the peer's certificate doesn't match.
- `disconnected`: ICE lost the path after the channel opened and didn't get it back within 10 s.
- `peer_closed`.
- `protocol`: a message or frame breaks the rules in [ICE](#ice).
- `flooding`: the peer sent more than the caller has consumed, see Sending.
- `send_queue_full`.
- `no_candidates`: no usable local socket.
- `internal`: a panic.
- `local`: `close`.

**Thread.** One thread per `denrei-rtc` instance runs every attempt. It waits on all the attempts' sockets and a wake-up handle (kqueue), and on the earliest timer. Calls are non-blocking and may come from any thread.
- Most calls post a command to the thread. The command queue holds at most 1,024 commands; a call that finds it full fails with `busy` and changes nothing.
- `consumed` doesn't use the queue either: it adds to a counter on the attempt, which the thread applies before it counts each new frame. An acknowledgement therefore never waits behind commands or socket reads, and can't be refused with `busy`.
- The instance's `closing` flag lives under the command queue's lock. A call checks it and enqueues under that one lock, and shutdown sets it under the same lock, so each command is either admitted before the cutoff or refused with `closed`. Commands admitted before the cutoff are still processed during shutdown, as part of it: every attempt ends with exactly one `closed` event (`local`), so no admitted command is lost without its attempt's `closed`.
- `close` and shutdown don't use the queue, so they work when it is full. They set a flag on the attempt or the instance and wake the thread, which acts on the flags before it takes the next command and before each socket's batch of reads. Revocation therefore always reaches the attempts it closes. Each step of an attempt also looks at both flags before its deadlines, so an explicit close that comes while a deadline passes ends the attempt with `local`.
- **Publication.** `begin` makes the attempt known to calls and to shutdown in the same step as admitting its command, under the queue's lock. After it has handed the id to its caller (for the C ABI, written it to `out_attempt`), it sets the attempt's `published` flag and wakes the thread. The thread holds every event for an attempt, in order, until it sees that flag, however long `begin` takes to return. A refused `begin` leaves nothing behind, so no event ever names an id the caller wasn't given. The Rust API has the same handoff: `begin_with` takes a closure that receives the id before any event for it can reach the sink, for a caller that routes events by id on another thread; plain `begin` publishes as it returns. If the handoff panics instead (a caller's `begin_with` closure that unwinds), a drop guard abandons the attempt: it closes with `local`, none of its events is delivered, and shutdown doesn't wait for it. After a panic, the thread sets the poisoned flag under the queue's lock too, so every attempt is either admitted before it, and then closes with `internal`, or refused.
- Rust callers get events on a channel. C callers get them through a callback on the `denrei-rtc` thread, which copies what it needs and returns at once.

**Sockets.** Each attempt binds one UDP socket per local address it uses, on a port the system chooses. The socket is bound to that address and to its interface (`IP_BOUND_IF`, `IPV6_BOUND_IF`), so its packets leave through that interface even when another interface has the default route.
- Its address is a local host candidate (signaled only if global, see [ICE](#ice)) and the base of the server-reflexive candidate found through it.
- str0m pairs a received datagram by its destination address and sends from a given source address. With one socket per address, the receiving socket names the destination, and the transmit's source names the socket. One wildcard socket would instead need the destination of every datagram (`IP_RECVDSTADDR`, `IPV6_RECVPKTINFO`) and a source address on every send, and it couldn't pick the interface.
- A few sockets per attempt are cheap: each side keeps at most 8 attempts open.
- Failures stay as local as they can.
  - Errors that concern one destination mark only the pairs toward that destination as failed, and the socket carries on with its other pairs. These are `EHOSTUNREACH`, `ENETUNREACH` and `EADDRNOTAVAIL` for a send to one address, and `EPERM` when Local Network access is denied for it. The socket then stops sending to that destination, except for one try a second, and every datagram meant for it still counts as a failed send; a send that succeeds clears the mark.
  - After 5 failed sends in a row toward a marked destination, and once no live socket of its family can reach it, str0m is told to drop the destination and every pair toward it (`invalidate_candidate`), so ICE moves on to other pairs instead of waiting for those checks to time out. The destination is matched by address, whatever its candidate came from: `denrei-rtc` records every remote address str0m sends to, and peer-reflexive candidates str0m learned are dropped the same way as signaled ones. str0m then refuses to learn that address again from a later check.
  - Errors on the socket itself drop the socket from the attempt, with its candidates. These are a failed bind, `EBADF`, `ENOTCONN` and other errors not tied to a destination, or 5 failed sends in a row toward every destination it has tried (for example a cellular interface without service, where every destination fails). The other sockets carry on.
  - The attempt closes with `no_candidates` only when no socket is left.
- Sockets live as long as their attempt. A network change starts a new attempt rather than rebinding.

**Interfaces.** Used: interfaces that are up, with IPv4 addresses other than loopback and link-local (a private IPv4 address still yields a server-reflexive candidate), and IPv6 global unicast addresses. Deprecated IPv6 addresses aren't told apart: reading the flag takes an ioctl whose argument layout the platform doesn't publish in a stable form, and a deprecated address still works for new traffic while it is valid.
- Left out by name: tunnels and VPNs (`utun*`, `ipsec*`, `gif*`, `stf*`), peer-to-peer Wi-Fi (`awdl*`, `llw*`), bridges (`bridge*`, for Internet Sharing and virtual machines) and `anpi*`. The configuration can name interfaces to use instead.
- Order: on iOS, the app passes the interface names in the order `NWPathMonitor` reports them, the one in use first. On the Mac, the interface of the default route comes first.
- At most 4 addresses are used, at most one per address family per interface, in that order.

**Gathering.** Host candidates are ready at once. STUN server names are resolved per path: for each socket, through its interface (`DNSServiceGetAddrInfo` with the interface index), on a helper thread because resolution blocks. An IPv6-only path gets the addresses its network synthesizes for an IPv4-only server (NAT64). A STUN server given as an IPv4 literal is resolved the same way on an IPv6-only path, which yields a synthesized address where the network offers one. The peer's IPv4 candidates aren't synthesized.
- Every socket sends a Binding request to every server address of its family, all at once, and retransmits after 250 ms, 500 ms and 1 s.
- The first valid answer on a socket gives its server-reflexive candidate. A valid answer matches a transaction id the gatherer sent, comes from that server's address, carries `XOR-MAPPED-ADDRESS`, and maps to an address of a signaled class, of the socket's own family and with a port other than 0. A mapped address equal to the host address adds nothing.
- Gathering ends when every socket is done, or 2 s after `begin`, whichever comes first. A socket is done when it has an answer, when it is dropped, or when it has no server: its family has no literal server and every resolution for it has finished without an address. Completion is judged only once every socket has its literal servers, so a socket without servers can't end gathering before another socket's first request.
- Answers to the gatherer's transactions are consumed by it; every other datagram goes to str0m.
- `ice.c` first lists one candidate per address family the side has, the server-reflexive one if there is one and otherwise the best global host one, then the others by priority, highest first. A sender that must shrink the push therefore drops candidates from the end ([05-protocol](05-protocol.md#signaling-messages)).

**Driving str0m.** Each received datagram is passed to str0m with the receiving socket's address as its destination. Then str0m's output is drained (transmits sent, events handled) until it returns a timeout, before the next datagram or timer is handled. Several inputs without draining in between overflow str0m's DTLS receive queue. A transmit goes out of the socket whose address is its source. Time comes from the monotonic clock.

**Timers.** str0m has no "failed" ICE state, so `denrei-rtc` enforces the deadlines itself:
- `open_by` (see [Signaling](#signaling));
- the STUN keepalive while the device waits for the answer;
- 10 s for a lost path to come back after the channel opened;
- 10 s for an unfinished frame.

The deadlines hold at the time of processing. Before each step of an attempt (a datagram, a command, a timer) and before each str0m event, `denrei-rtc` checks them against the current time, so a datagram read after `open_by` can't open the channel, and a path that comes back after the 10 s can't clear the limit. For the events that would open the channel, clear the limit or finish a frame (the channel opening, ICE connected, a data channel message), and for a gatherer answer before its mapping is applied, the clock is read again at that point, not taken from the start of the step. What remains is the few microseconds between that check and the action.

The channel's handshake deadline, keepalive and silence limit run on top, as on the local path ([Limits](#limits)).

**Sending.** `denrei-rtc` splits each frame into messages and reassembles received ones ([ICE](#ice)).
- The send queue holds frames that SCTP hasn't taken yet, and is bounded like the local connection's.
- **Cap and threshold.** SCTP's buffered amount is capped at 512 KiB (`RtcConfig::set_sctp_max_buffered_amount`), and the data channel's buffered-amount-low threshold is set to 256 KiB. They are set together, with this invariant: the cap minus the threshold is at least 65,537 bytes, one maximum message with a byte to spare. Then SCTP refuses a message only while the buffered amount is above the threshold, so a refusal is always followed by a crossing below it. A unit test checks the invariant on the configured values.
- A frame is handed to SCTP one message at a time. When SCTP refuses a message, the frame keeps its offset. When str0m reports that the buffered amount fell below the threshold, `denrei-rtc` retries the pending messages from that offset, with room for a maximum-size message. `written(n)` advances only when a frame's last message is accepted.
- Received frames are bounded per attempt by what the caller hasn't consumed yet. That is every frame delivered (`frame`) and not yet acknowledged with `consumed`: at most 256 frames or 4 MiB. A peer that goes past either closes the attempt with `flooding`. The daemon's tokio wrapper and DenreiKit's Swift wrapper call `consumed` once the frame is in the channel layer's own bounded queue, so the bound holds across the handoff. The channel's acknowledgements keep a well-behaved peer far below it.

**Known failures.** These are outcomes the app reports, not errors in `denrei-rtc`:
- Both sides behind NATs with endpoint-dependent mapping ("symmetric"): STUN succeeds, but no pair answers. `not_connected`; the app says this network can't connect directly.
- An IPv6-only path on one side and an IPv4-only peer: no address family in common, since the peer's IPv4 candidates aren't synthesized. `not_connected` with that detail, reported the same way.
- Local Network access denied on the iPhone: checks to addresses on the iPhone's own network fail, and the other pairs carry on. When none opens, the app adds that Local Network access is off, since it knows the permission's state.

**C ABI.** The ABI has `denrei_rtc_new(config, callback, context)`, `denrei_rtc_begin`, `denrei_rtc_apply_remote`, `denrei_rtc_send`, `denrei_rtc_consumed`, `denrei_rtc_close`, `denrei_rtc_set_interfaces` and `denrei_rtc_free`, with the API above. `config` is JSON: the STUN servers, the interface settings and whether to ask for a [port mapping](#port-mapping) (`port_mapping`, off unless set).
- **Time.** Deadlines are relative milliseconds (`uint32_t`), converted to the monotonic clock once, during the call.
- **Handles.** Instances and attempts are `uint64_t` ids, never pointers, and never reused within the process. `denrei_rtc_new` returns an instance id. `denrei_rtc_begin` returns the attempt's id synchronously, before any event for it.
- **Buffers.** Every input buffer (`config`, `ice`, frames, interface names) is copied before the call returns. An event passed to the callback has the attempt, the kind, a reason code, and bytes that are valid only during the call.
- **Instance lifetime.** A process-wide table, `Mutex<HashMap<u64, Arc<Inner>>>`, maps instance ids to their inner objects. `Inner` holds the state, the `closing` flag, the attempts and the worker's channel.
  - Every ABI call looks the id up and clones the `Arc` under the table lock, then releases the lock and checks `closing` before anything else. An id that isn't in the table gets `DENREI_RTC_CLOSED`.
  - `denrei_rtc_free` sets `closing` and wakes the worker, then removes the entry from the table, both under the table lock, and returns at once. A call that still holds the `Arc` is refused from the same moment as one that no longer finds the entry: there is one cutoff.
  - A call that races `denrei_rtc_free` either got the `Arc` first, and then runs against a closing instance and returns `DENREI_RTC_CLOSED`, or finds no entry and returns `DENREI_RTC_CLOSED`. No pointer from the caller is ever dereferenced, so there is nothing to use after free. The memory goes when the worker and the last running call drop their `Arc`s.
  - The worker sees `closing`, closes every attempt (`local`), stops, and delivers `released`, once. `released` is the last event of the instance, and the callback context is retained until then.
  - A call on an attempt id that is closed, or unknown to the instance, also returns `DENREI_RTC_CLOSED`.
  - `denrei_rtc_free` is meant to be called from outside the callback. Called from it, it still returns at once, and the worker stops after the callback returns.
- **Header.** `daemon/crates/denrei-rtc/include/denrei_rtc.h` declares the ABI, and a test checks it against the Rust definitions. Calls return `DENREI_RTC_OK` or one of `DENREI_RTC_CLOSED`, `DENREI_RTC_BUSY`, `DENREI_RTC_INVALID` (an argument breaks a limit), `DENREI_RTC_REFUSED` (the call doesn't fit the attempt's state, such as a second `apply_remote`) and `DENREI_RTC_POISONED`. `denrei_rtc_set_interfaces` takes the names as a JSON array.
- **Swift side.** DenreiKit's wrapper owns the instance and serializes teardown on its own queue, though safety doesn't depend on it. It calls `denrei_rtc_consumed` as described in Sending, and releases its context only on `released`.
- **Panics.** They are caught at every ABI entry and in the worker loop. A panic in the worker, for example while applying an `ice` after `denrei_rtc_apply_remote` returned, closes every attempt with `internal` and poisons the instance: later calls return an error, and only `denrei_rtc_free` still acts. Nothing unwinds into Swift. The daemon uses a new instance for later attempts.

## Choosing a path

When the app comes to the foreground or needs to reconnect:

1. It browses for the host's tags. If a candidate is found within 1 s, it connects locally.
2. Otherwise, or when no local candidate connects, it starts an internet attempt, and keeps browsing. If the host appears locally meanwhile, the device also connects locally. Both paths stay eligible until one finishes its handshake: a local candidate appearing doesn't cancel the internet attempt, and neither does a data channel opening.
3. The first channel to finish its handshake is used, and the other path's attempts are closed. During pairing, the device waits for the daemon's first authenticated record on that channel before it closes the other path ([Signaling](#signaling)). A network change or a broken connection starts over at step 1, resuming the channel on whichever path connects first (below).

The daemon accepts channels from both paths at any time. A device may have several channels at once (the app and an extension).

## Connection lifecycle (device)

```
app foreground ─▶ choose a path ─▶ resume the channel ─────────────────▶ live
                                  └▶ (or) handshake ─▶ hello/resume ─▶ live
                                                                         │
app background ─▶ keep alive while iOS allows (beginBackgroundTask) ─▶ close cleanly
```

- **Channel resumption.** Within 10 minutes of losing its transport, a channel moves to a new one without a handshake: the app sends `r1` in place of `m1` on the new connection or data channel, and both sides send again what the other hasn't acknowledged ([06-security](06-security.md#channel-resumption)). Nothing is lost and no `hello` is needed. The app also moves a channel on purpose: when the host appears on the local network while it uses the internet path, it connects locally and resumes the channel there, then lets the internet attempt close (the daemon lets the old transport go before it sends `r4`, and writes nothing more on it), and the reverse when the local network goes away.
- **Fast resume.** When the channel can't be resumed (the host refused, or the app lost it), the app makes a new one. It keeps its last sequence numbers per session; after the handshake it sends `hello` with them, and the daemon replies with the missing events, then streams live ([05-protocol](05-protocol.md#hello)).
- **Device outbox.** Commands created while offline (typed instructions, decisions from notifications) are stored in the App Group container and sent in order after reconnecting. Each has a `command_id` and a creation time. A command sent as a push stays in the outbox as "sent, unconfirmed" until a channel shows its result. The app shows commands that are older than `staleThreshold` as "not sent" and lets the user send them again or discard them.
- **Host unreachable.** The app shows the host as unreachable, with the time it was last connected and the reason of the last attempt. Sending is disabled; queueing locally is allowed.
- **Backoff.** Retries use exponential backoff with jitter: 0.5 s to 30 s for the local path, 5 s to 60 s for internet attempts, because each costs two pushes. In the foreground, a network change (`NWPathMonitor`) triggers an immediate retry.

## Push gateway

A Cloudflare Worker ([ADR-0011](../adr/0011-official-builds-and-push-gateway.md)). It keeps no state except counters for rate limits, and signs what it needs to remember. The official builds use the project's gateway, whose URL is built into the apps. Self-built apps use their own deployment of `gateway/`.

One deployment serves one APNs environment. The project runs a production gateway for release builds and a sandbox gateway for development builds; each build knows which one it uses.

Configuration: the secrets `APNS_KEY_P8`, `APNS_KEY_ID`, `APNS_TEAM_ID` and `GATEWAY_KEY` (an Ed25519 private key that signs bindings); the variables `TOPIC_IOS` (the iOS app's bundle ID), `TOPIC_MAC` (the Mac app's bundle ID) and `APNS_ENVIRONMENT` (`sandbox` or `production`); two rate-limit bindings and a Durable Object for the limits below.

### Bindings

Before anyone can push to an APNs token, the app that owns the token proves it receives pushes there, and gets a **binding** from the gateway:

1. The app sends `POST /v1/bind` with its token, `app` (`ios`, `ios-liveactivity`, `ios-start`, `mac`) and its owner key: the host signing key for the Mac app (the daemon signs for it), the device signing key for the iOS app.
2. Before sending anything, the gateway applies its limits for binding, in a shared counter (a Durable Object keyed by a hash of the environment, topic and token, since Cloudflare's rate-limit binding counts per location and only over short windows): at most 3 unauthenticated challenges per token per hour, and 20 per client IP address (for IPv6, per /64). In front of the counter, a rate-limit binding refuses more than 5 unauthenticated requests a minute from one client address, so that traffic never reaches it. A renewal request signed by the owner of the token's current binding has its own budget, so strangers who know the token can't use up the owner's renewals; the gateway counts each renewal once and refuses it when it comes again while its `t` is fresh. The counter checks that freshness again by its own clock, and keeps its record of a renewal a little past it, so a renewal can't count twice at the end of its window. Then it pushes a challenge to the token as a `background` push (priority 5, nothing visible): `c = HMAC-SHA-256(K_bind, "denrei-bind/1" || env || topic || token || app || owner || t)`, with `t` the current Unix time and `K_bind` a secret derived from `GATEWAY_KEY` (byte for byte, with the fields length-prefixed, in [Canonical forms](#canonical-forms)). The push carries `c` and `t`. It has `apns-expiration: 0`: APNs delivers it now or never and doesn't store it, so a stranger's challenges can't displace a notification that APNs is holding for an offline device (it keeps one per app). The app retries a binding that hasn't completed (step 3).
3. The app sends `POST /v1/bind/confirm` with the same fields, `t`, `c`, and `Sign(owner, "denrei-bind-confirm/1" || c)`. The gateway recomputes `c`, checks that `t` is less than 10 minutes old (and at most 60 s ahead, see [clock differences](#canonical-forms)) and checks the signature. It returns the binding `{"token", "app", "env", "topic", "owner", "issued", "expires"}`, signed with `GATEWAY_KEY`. Confirming the same challenge again returns an equal binding. Background pushes can be slow, so the app retries a binding that hasn't completed with backoff.

Live Activity tokens (`ios-liveactivity` for one activity, `ios-start` for push-to-start) can't receive a challenge. They are **bearer capabilities**: whoever knows such a token can address that app's Live Activities. The app gets their bindings with `POST /v1/bind/child` ([below](#canonical-forms)), naming its own `ios` binding in a request signed by the same owner; the gateway checks the parent binding and issues a **child binding** for the same owner that expires no later than the parent, and that only `liveactivity` pushes of the matching event (`start` for `ios-start`, `update` and `end` for `ios-liveactivity`) can use. At most 60 child bindings are issued per parent token an hour, in the parent token's counter. The app asks for a new child binding when the token changes and after it renews the parent. Live Activity content is minimal by design ([ADR-0008](../adr/0008-minimal-live-activity-content.md)), and its buttons act only on data the app has verified ([08-notifications](08-notifications.md#live-activities)).

A binding is valid for 400 days. The Mac app and the iOS app renew it once fewer than 30 days remain: at start, and at least once a day while running. A new token needs a new binding.

### Push addresses

A recipient lets one peer push to it by giving that peer a **push address**, signed by the recipient:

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

- `gen` counts the addresses an owner has issued. A receiver keeps, per **slot** (the owner, the binding's `app`, and for Live Activities the activity id), the address with the highest `gen`, and ignores older ones, so a replayed or reordered update can't roll it back. Pairing again doesn't reset this: the host keeps each slot's highest `gen` and `410` marks, and a held address the pairing doesn't renew can't be used any more.
- An address expires no later than its binding. The Mac app's addresses for devices expire after 30 days, which bounds how long a revoked device can still make the Mac app receive pushes. A device's addresses for a host expire after 400 days.
- **Renewal.** An owner issues a new address when its token or binding changes, and when the current one has less than a third of its lifetime left (unless a new one wouldn't last longer, as when the binding ends first). The Mac app also issues new ones when the discovery key is replaced, so `host.address` carries the new key and its epoch to each device until it is acknowledged. It sends the address over a channel (`welcome` for the host, `push.addresses` for the device) or, without a channel, as a quiet sealed push (`host.address`, `push.addresses`). The receiver acknowledges each new address with `address.ack` naming the slot and `gen`, over a channel or as a sealed push, and acknowledges again when it receives a generation it already has, so a lost acknowledgement doesn't stall renewal. The owner keeps the latest generation pending and resends it with backoff over any route that still works (a channel, where it is offered again every 5 minutes, or a push with a valid address for the receiver) until it is acknowledged, also after the address it replaces has expired.
- A `410` from the gateway concerns only the address that request used. The sender stops using that address and waits for a newer one. It keeps the address's `gen`, so the same address arriving again doesn't revive it.
- If both sides' addresses have become unusable, the internet path can't recover by itself. One connection over the local path (Personal Hotspot) exchanges new ones; otherwise the device pairs again ([09-setup-and-operations](09-setup-and-operations.md#failure-behavior)).
- A pairing address (`purpose: "pair"`) lets the device push before it is paired. Its `sender` is a key derived from the ticket secret ([06-security](06-security.md#pairing)), it expires with the ticket, and the gateway allows only `sealed` pushes with it.

### Requests

`POST /v1/push` with a JSON body of at most 8 KiB:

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
| `id` | A random 16-byte id, for the gateway's logs and errors. Recipients rely on the ids inside sealed messages instead, which the gateway can't change |
| `kind` | `sealed`, `alert`, `background` or `liveactivity` (below) |
| `urgent` | For `sealed`: true for signaling and commands, which someone is waiting for; false for address updates |
| `from` | For `sealed` and `alert`: the sender's id (`host_id` or `device_id`), which the recipient needs to open the sealed message |
| `expires` | Unix time, at most 600 s ahead (660 s by the gateway's clock, see [clock differences](#canonical-forms)). Also the APNs expiration, which the gateway caps at 600 s ahead |
| `collapse` | Optional APNs collapse id, at most 64 bytes |
| `alert` | For `alert`: `thread`, `level` (`passive`, `active` or `time-sensitive`), `priority` (5 or 10) |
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
| `alert` | `{"title", "body"}`: required for `start`, optional for `update`, not for `end` |
| `attributes-type`, `attributes` | `start` only, required: the activity type's name and its attributes (a JSON object) |
| `input-push-token` | Optional, `start` only: `true` to have iOS hand the started activity's update token to the app |

The gateway checks, in order: the binding's signature (its own key) and validity; the address signature against the binding's owner, and its expiry; the request signature against the address's `sender`; `address_sig`; the request's expiry; and that the binding's `app`, the address's `purpose` and `kind` fit together. Then it builds the APNs request itself:

| `kind` | To | APNs request |
| --- | --- | --- |
| `sealed`, urgent | Mac app | `alert` push, priority 10, with `content-available: 1` and a fixed text ("A device is connecting"). The Mac app never asks for permission to show notifications, so macOS doesn't display it; the app receives it in `application(_:didReceiveRemoteNotification:)` while it runs. Whether this delivery is prompt and reliable for a menu bar app that isn't frontmost is checked in M5 with the exported app ([Q14](../open-questions.md)); if it isn't, these become `background` pushes |
| `sealed`, urgent | iOS app | `alert` push, priority 10, `content-available: 1` and `mutable-content`, with a fixed text ("Your Mac answered"). `content-available` makes iOS hand it to the app in `application(_:didReceiveRemoteNotification:fetchCompletionHandler:)` whether or not the app may show notifications. The app in the foreground doesn't present it. If the app went to the background meanwhile, the Notification Service Extension replaces the text with "Open denrei to connect" |
| `sealed`, not urgent | Mac app or iOS app | `background` push, priority 5, `content-available: 1` |
| `alert` | iOS app | `alert` push with a fixed generic text ("New activity"), `mutable-content`, and the given thread, level and priority. No category: the Notification Service Extension sets it after it has verified the content ([08-notifications](08-notifications.md#actions)) |
| `background` | iOS app | `background` push, priority 5, `content-available: 1` and no other payload (refresh). The app has the Remote notifications background mode |
| `liveactivity` | iOS app's Live Activity tokens | `liveactivity` push to the topic `<TOPIC_IOS>.push-type.liveactivity`, with the payload's priority. The `aps` dictionary has `timestamp`, `event`, `content-state`, `stale-date`, `relevance-score`, `dismissal-date`, `alert`, `attributes-type`, `attributes` and `input-push-token: 1` from the payload's fields, each only when given |

The APNs payload carries `"denrei": {"v": 1, "f": from, "s": payload}` for `sealed` and `alert`. The exact payloads of each kind, including the fields ActivityKit requires (`timestamp`, `event`, `attributes-type` and the `alert` for `start`, and `input-push-token` where the app wants a token for a remotely started activity), are fixed in the gateway's tests. The sender checks both budgets before sending: the final APNs payload, which the gateway builds the same way for every request of a kind, must fit 4 KB, and the request body 8 KiB. The gateway refuses larger ones with `413`. Messages that can't fit go over a channel instead ([05-protocol](05-protocol.md#signaling-messages)).

Responses: `200 {"ok": true}`; `400` malformed; `403` a signature or a combination doesn't check out; `410 {"error": "Unregistered"}` when APNs reports the token as no longer valid (the sender drops the address; see the address renewal above); `413`; `429` with `Retry-After` when the recipient's limit is reached; `502` when APNs fails.

The rate limit is 30 pushes per minute per token. Cloudflare's rate-limit binding counts per location, so the limit is approximate; APNs throttles excessive pushes to one device on its own as well.

`GET /v1/healthz` answers `ok`.

### Canonical forms

What is signed or MACed, byte for byte. The vectors cover each ([05-protocol](05-protocol.md#test-vectors)).

- **Signed objects.** Bindings, push addresses and push requests travel as `{"body": B, "sig": S}`, where `B` is the base64url text (no padding) of a UTF-8 JSON object and `S` the base64url signature. The signature covers the ASCII bytes of `B` as sent, after a context string, and receivers never re-encode `B`. A receiver verifies before it decodes `B`, except where the key that verifies it is inside: a push address names its owner in the binding it carries. There it decodes `B` first, bounded by the size of what carries it (at most 8 KiB for a push request), reads only what leads to the key, and acts on nothing: no field of `B` counts until `S` verifies with that key. Fields a reader doesn't know are ignored.
- **Keys and tokens in bodies.** Public keys are base64url of the 65-byte SEC1 uncompressed point. APNs tokens are lowercase hex. Times are Unix seconds.
- **Bindings.** `S = Ed25519(GATEWAY_KEY, "denrei-binding/1" || B)`. The body is `{"v": 1, "token", "app", "env", "topic", "owner", "issued", "expires"}`, with `issued` the challenge's `t` and `expires = issued + 400 days`, so confirming the same challenge again returns the same bytes. Only the gateway checks this signature; the apps read the body for `expires` and pass the binding on as received.
- **Length-prefixed strings.** `lp(x)` is the length of the UTF-8 bytes of `x` as a 2-byte big-endian number, then the bytes; `u64(t)` is `t` as 8 bytes big-endian.
- **Challenges.** `K_bind = HKDF-SHA-256(salt = "denrei-bind-key/1", ikm = the 32-byte Ed25519 seed of GATEWAY_KEY, info = "", 32)`, and `c = HMAC-SHA-256(K_bind, "denrei-bind/1" || lp(env) || lp(topic) || lp(token) || lp(app) || lp(owner) || u64(t))`, with `owner` as the base64url text. The challenge push is `{"aps": {"content-available": 1}, "denrei": {"v": 1, "bind": {"c": "<base64url>", "t": t}}}`.
- **Bind requests.** `POST /v1/bind` takes `{"token", "app", "owner"}` and answers `202 {"ok": true}` once the challenge is sent. Without a renewal, it answers `202` whatever APNs says about the token, so it can't be used to learn whether a token is valid; only an answer that isn't about the token (an APNs failure, or a refusal of the gateway's own credentials such as `TooManyProviderTokenUpdates`) gives `502`. A renewal adds `"renew": {"binding": {...}, "t": t, "sig": Sign(owner, "denrei-bind-renew/1" || lp(binding.sig) || u64(t))}`, with the current binding for the same token, app and owner, and `t` less than 10 minutes old. `POST /v1/bind/confirm` takes `{"token", "app", "owner", "t", "c", "sig"}` with `sig = Sign(owner, "denrei-bind-confirm/1" || c)` over the 32 raw bytes of `c`, and answers `200 {"binding": {...}}`.
- **Clock differences.** The gateway allows a sender's clock to be up to 60 s off its own. A `t` (of a confirmation, a renewal or a child binding) counts as fresh while it is at most 60 s ahead of the gateway's clock and less than 10 minutes behind it, and a push request's `expires` may be up to 660 s ahead. The APNs expiration the gateway sets is still at most 600 s ahead by its own clock.
- **Child bindings.** `POST /v1/bind/child` takes `{"token", "app", "parent": {...}, "t", "sig"}`, with `app` `ios-liveactivity` or `ios-start`, `parent` the app's `ios` binding as received, `t` less than 10 minutes old (and at most 60 s ahead) and `sig = Sign(owner, "denrei-bind-child/1" || lp(parent.sig) || lp(app) || lp(token) || u64(t))`, `owner` being the parent's. The gateway checks the parent's signature, that it is an `ios` binding of this deployment that hasn't expired, `t` and `sig`, and answers `200 {"binding": {...}}` with the body `{"v": 1, "token", "app", "env", "topic", "owner", "issued", "expires"}`: `env`, `topic` and `owner` the parent's, `issued = t` and `expires = min(t + 400 days, parent's expires)`. The same request returns the same bytes. Nothing is sent to the token.
- **Push addresses.** `S = Sign(owner, "denrei-push-address/1" || B)`, with the body shown above (`binding` is the binding object as received).
- **Push requests.** `S = Sign(sender, "denrei-push-request/1" || B)`, with the fields in the table above. Absent optional fields are left out, not `null`.
- `Sign` is P-256 ECDSA with SHA-256, 64 bytes `r || s` ([06-security](06-security.md#keys)).

### What the gateway checks, and what it can do

- A push needs a binding, which only the token's app can get, and an address its owner signed for the sender. Knowing a token isn't enough to push to it, and a leaked address is useless without the sender's key.
- The gateway holds the APNs key. Whoever controls it can push anything to any token it has seen, including visible alerts with its own text and Live Activity states, without a binding. It can't read sealed payloads or forge them: they are signed inside by the sender's identity key, and the apps act only on verified content. It can drop, delay or replay pushes. Receivers reject replays by the `id` inside sealed messages, the `attempt` id and `command_id`, and by time windows ([06-security](06-security.md#sealed-messages)).
- Whoever can read a request between a sender and the gateway (which takes access to its TLS connection) can send that push request again until it expires. The gateway keeps no state per push to stop this: receivers drop the repeats as above, and the token's rate limit bounds them. The APNs expiration is the request's `expires`, but at most 600 s ahead and no later than the address and the binding.

## Limits and costs

- Conversations take only direct paths, so their volume costs nothing beyond the owner's own network.
- The gateway handles two pushes per internet connection, and one per notification or Live Activity update, plus a binding now and then. With the daemon's coalescing and limits ([08-notifications](08-notifications.md#rate-limits)), one active user causes at most a few hundred requests a day.
- If the gateway or APNs is down, internet connections and notifications don't work. Local connections do.
- The bind limits stop one client address, not traffic spread over many. Such traffic can make the gateway create a counter, write it and send a silent challenge for each fresh, well-formed token, which costs the deployment's Durable Object and Worker quota (and the challenged apps nothing visible). The answer then is a rate-limiting rule in front of `/v1/bind` at Cloudflare's edge.
