# ADR-0012: WebRTC with str0m on both sides, behind one Rust crate

- Status: Accepted, amended by [ADR-0035](0035-the-iphone-app-on-the-device-core.md): the app reaches `denrei-rtc` through the device core, so it has no C ABI of its own and no `FrameTransport`
- Date: 2026-12-15
- Resolves: [Q7](../open-questions.md#q7-webrtc-libraries)
- Amends: [ADR-0003](0003-rust-host.md) (the host's WebRTC library)

## Context

The internet path is one WebRTC data channel between the device and the daemon ([ADR-0009](0009-direct-connections-only.md), [04-transport](../spec/04-transport.md#internet-path)). It needs very little of WebRTC: one reliable, ordered data channel; ICE with host and server-reflexive candidates and no TURN; no trickle; DTLS with a fingerprint that the signed, sealed signaling carries. It needs no audio, no video and no SDP negotiation, because both ends are denrei and the signaling carries only what differs between attempts (ICE credentials, the certificate fingerprint and up to 8 candidates).

The usual stacks are built around SDP and media. On iOS, Google's WebRTC framework brings the whole audio and video engine: its arm64 binary is about 12.5 MB, and it links AVFoundation, VideoToolbox, Metal and more. With it, each side would build an SDP from the compact signaling fields with its own template, parse its local description back, and keep both stacks in step, with test vectors that run against both and need checking at every upgrade of either stack.

str0m is a WebRTC implementation in Rust that does no I/O itself: the caller feeds it datagrams and the time, and sends what it outputs. Its direct API sets up a session without SDP: local and remote ICE credentials, the ICE role, the DTLS role, the remote fingerprint, and a data channel negotiated out of band. It runs on iOS as well as on macOS.

## Decision

- **str0m's direct API on both sides, and no SDP anywhere.** The setup is in [04-transport](../spec/04-transport.md#ice).
  - **ICE roles.** The device starts as the ICE controlling agent, and the daemon as the controlled one.
  - **DTLS and SCTP roles.** Separately, the device is the DTLS and SCTP client and the daemon the server; those roles stay put if ICE resolves a role conflict.
  - **Data channel.** The data channel `denrei/1` is negotiated out of band with id 0, reliable and ordered, with an SCTP maximum message size of 65536.
  - **Certificates.** Each attempt has a fresh DTLS certificate. The remote fingerprint is always checked, and the check is never turned off. DTLS starts only on a nominated pair that answered authenticated checks.
- **The `rust-crypto` backend, with no C code.** The backend's certificate generator pulls in aws-lc, a C library, only to sign the self-signed certificate. A small patch to `str0m-rust-crypto`, vendored in the daemon workspace and applied with `[patch.crates-io]`, generates the certificate with `rcgen` and a `p256` signer instead. A second one, to `str0m-proto`, makes str0m's random values (ICE transaction ids, the role tie-breaker, generated ids) come from the operating system's random source instead of a non-cryptographic generator. A test in `denrei-rtc` checks that its dependency tree has no crate that builds C code, for the Mac and both iOS targets. The patches go away when the published crates offer the same.
- **One crate, `denrei-rtc`, in the daemon workspace, owns the whole internet transport.** It binds the UDP sockets, gathers host and server-reflexive candidates (with its own small STUN client), runs str0m on its own thread, splits frames into data channel messages and reassembles them, and enforces the attempt timers. Its API is at the level of frames: begin an attempt and get the local `ice`, apply the remote `ice`, send frames, receive frames and status events, close ([04-transport](../spec/04-transport.md#denrei-rtc)).
- **Only public candidates are signaled.** Signaled and accepted candidates are server-reflexive ones and host ones with global unicast addresses, never private, unique local, loopback, link-local or shared (100.64/10) ones. Server-reflexive candidates go without their related address. `denrei-rtc` enforces the limits itself, at the datagram layer below str0m, which sees every datagram str0m emits:
  - at most 16 distinct (socket, remote address) tuples per attempt;
  - a rolling budget per destination address for all outgoing datagrams;
  - datagrams to private addresses only toward a peer-reflexive address that sent an authenticated check;
  - each Binding response must come from the address its request went to.

  Credentials and candidate strings have fixed limits that are checked before str0m sees them. A device and a Mac on the same network use the local path. This keeps a signaled candidate from directing traffic at the other side's own network, and bounds what it can direct at anyone else ([06-security](../spec/06-security.md#threats-and-mitigations), T16).
- **The daemon links `denrei-rtc` as a crate.** RtcLinks bridges its events to tokio and hands each open data channel to the same peer task as a local connection.
- **The iOS app links `denrei-rtc` as a static library** (an xcframework with device and simulator slices, and a macOS slice for DenreiKit's tests) behind a small C ABI. DenreiKit wraps it as a `FrameTransport`, so the existing channel code runs on it unchanged. Swift does no ICE, no gathering and no fragmentation. It passes the `ice` JSON through into the sealed signaling messages, and it tells `denrei-rtc` which interfaces the system prefers.

## Alternatives

- **webrtc-rs on the host and Google's WebRTC framework on iOS.** Two different stacks, each with an SDP template, a parser for its local description, and test vectors that must pass on both. They have different threading models and data channel APIs, and every upgrade of either one can change SDP details. The framework adds about 12.5 MB to the app, against about 1.8 MB for `denrei-rtc` ([08](../spec/08-setup-and-operations.md#build-and-install-the-ios-app)). Trimming it to data channels would mean maintaining our own build of it.
- **A hidden `WKWebView` running `RTCPeerConnection` on iOS.** It adds no binary size, but it brings back SDP, adds a JavaScript bridge for every frame, and depends on a web view that the system may suspend or tear down. It also leaves the host's stack as a separate implementation.
- **str0m on both sides, with the sockets and timers in each app.** That is a thinner library, but then ICE gathering, the STUN client, the socket rules, fragmentation and the timers would exist twice, in Rust and in Swift, and be tested twice. With `denrei-rtc` owning them, both ends run the same code, and tests that connect two instances cover both sides at once.

## Consequences

- One implementation of the internet path, tested end to end in-process (two instances over real UDP sockets on loopback). In that test, the channel opens a few milliseconds after the remote `ice` is applied, and 1 MiB goes each way in about 60 ms.
- The iOS build gains a Rust step: `scripts/build-rtc-xcframework.sh` builds the xcframework for `aarch64-apple-ios`, `aarch64-apple-ios-sim` and `aarch64-apple-darwin` with the toolchain the repository pins, plus a C header. The library adds about 1.8 MB to the installed app (built for size, with full LTO) and links only the system library.
- str0m changes quickly and makes breaking changes between minor versions. `denrei-rtc` pins exact versions of str0m and its crypto crates, keeps the vendored patches in step with them, and upgrades deliberately, running the two-instance tests.
- str0m's direct API can panic when the session is configured inconsistently. `denrei-rtc` is its only user and configures it in one fixed order. The static library is built with `panic = "unwind"`, and panics are caught at every C ABI entry and in the worker loop. A worker panic closes every attempt with the reason `internal` and poisons the instance, so later calls return an error. Nothing unwinds into Swift. The daemon uses a new instance for later offers.
- The C ABI has an explicit ownership contract ([04-transport](../spec/04-transport.md#denrei-rtc)):
  - `begin` returns a stable attempt handle before any event for it.
  - Input buffers are copied during the call.
  - Instances and attempts are `u64` ids, never pointers, and never reused in the process. A process-wide table maps them to reference-counted inner objects. Each call clones its `Arc` under the table lock and checks a `closing` flag first.
  - `free` removes the entry and sets `closing`, so a racing call either runs against a closing instance or finds nothing, and returns `DENREI_RTC_CLOSED` either way. No caller pointer is dereferenced after free. `released` comes after the worker stops, and the callback context is retained until then.
  - `free` is deferred when called from the callback.
  - Shutdown and `close` are flags plus a wake-up, not queued commands, so they work when the command queue is full.
  - Deadlines cross the ABI as relative milliseconds.
  - Received frames count against a bound until the caller acknowledges them with `consumed`.
  - DenreiKit serializes teardown on its own queue, though safety doesn't depend on it.
- The internet path doesn't reach every network. Two NATs with endpoint-dependent mapping, or an IPv6-only path against an IPv4-only peer (unless NAT64 happens to reach the peer's IPv4 candidates, which is best effort for IPv4 literals), leave no working pair, and the app reports it as a network that can't connect directly. Hardware validation on real networks is part of M6.
- str0m has no "failed" ICE state, so `denrei-rtc` enforces its own deadline for the channel to open, and reports why it didn't ([04-transport](../spec/04-transport.md#denrei-rtc)).
- The fingerprint check binds the data channel to the sealed signaling, which binds it to both identities ([06-security](../spec/06-security.md)). A per-attempt certificate gives no long-lived identifier to the network.
