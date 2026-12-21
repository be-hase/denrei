import CryptoKit
import Foundation
import Synchronization
import Testing

@testable import DenreiKit

/// An internet attempt in memory: the test plays `denrei-rtc` and the daemon.
final class FakeAttempt: InternetAttempt {
    let wire = MemoryTransport()
    let ice: Ice
    /// What `apply` was given.
    let applied = Mutex<(Ice, Duration)?>(nil)
    /// Gets one item when the test opens the data channel, or ends with the reason it didn't.
    let open = Inbox<String>()
    let closedWith = Mutex<ConnectionError?>(nil)

    init(ice: Ice) { self.ice = ice }

    func gathered() async throws(ConnectionError) -> Ice { ice }
    func apply(remote ice: Ice, openWithin: Duration) throws(ConnectionError) {
        applied.withLock { $0 = (ice, openWithin) }
    }
    func opened() async throws(ConnectionError) -> String { try await open.next() }

    func send(_ payload: Data) throws(ConnectionError) { try wire.send(payload) }
    func flush() async throws(ConnectionError) { try await wire.flush() }
    func receive() async throws(ConnectionError) -> Data { try await wire.receive() }
    func close(_ reason: ConnectionError) {
        closedWith.withLock { if $0 == nil { $0 = reason } }
        open.finish(reason)
        wire.close(reason)
    }

    /// Waits until the answer is applied.
    func waitApplied() async throws {
        for _ in 0..<2000 where applied.withLock({ $0 }) == nil { try await Task.sleep(for: .milliseconds(5)) }
        try #require(applied.withLock { $0 } != nil, "the answer wasn't applied")
    }
}

final class FakeRtc: InternetRtc {
    let ice: Ice
    let attempts = Mutex<[FakeAttempt]>([])
    let begun = Inbox<FakeAttempt>()

    init(ice: Ice) { self.ice = ice }

    func beginAttempt(openWithin: Duration) throws(ConnectionError) -> any InternetAttempt {
        let a = FakeAttempt(ice: ice)
        attempts.withLock { $0.append(a) }
        begun.append(a)
        return a
    }
}

/// The relay, with the test's Mac behind it: opens each offer as the daemon does, and
/// replies as the script says (no reply once the script is used up).
final class FakeRelay: Sendable {
    enum Reply: Sendable {
        /// No reply: the Mac is still gathering.
        case none
        /// The host's `rtc.answer` for the offer's attempt.
        case answer
        /// The answer, after this long.
        case late(Duration)
        /// `rtc.reject` with this code.
        case reject(String)
        /// `unpaired` for this enrollment.
        case unpaired(Int64)
        /// An answer sealed by another host.
        case foreign
        /// An answer sealed by this host key (another paired Mac's, say).
        case answerBy(P256.Signing.PrivateKey)
        /// An answer for another attempt.
        case otherAttempt
        case error(RelayError)
        /// Held until `release`, then no reply.
        case hang
    }

    /// A request as the gateway took it.
    struct Request: Sendable {
        let message: String
        let grant: Signed
        let signer: P256.Signing.PublicKey
        /// The offer, opened.
        let json: Data
        let at: ContinuousClock.Instant

        var fields: [String: Any] { (try? JSONSerialization.jsonObject(with: json)) as? [String: Any] ?? [:] }
        var attempt: Data { (try? Base64URL.decode(fields["attempt"] as? String ?? "")) ?? Data() }
        var id: String { fields["id"] as? String ?? "" }
    }

    let hostSign: P256.Signing.PrivateKey
    let hostBox: P256.KeyAgreement.PrivateKey
    let device: SoftwareDeviceKeys
    let ice: Ice
    let requests = Inbox<Request>()
    let all = Mutex<[Request]>([])
    let script = Mutex<[Reply]>([])
    /// One per held request, in order.
    let held = Mutex<[Inbox<Void>]>([])

    init(hostSign: P256.Signing.PrivateKey, hostBox: P256.KeyAgreement.PrivateKey, device: SoftwareDeviceKeys, ice: Ice) {
        self.hostSign = hostSign
        self.hostBox = hostBox
        self.device = device
        self.ice = ice
    }

    func reply(_ replies: Reply...) { script.withLock { $0 += replies } }
    var count: Int { all.withLock { $0.count } }
    var times: [ContinuousClock.Instant] { all.withLock { $0.map(\.at) } }
    /// Lets every held request answer.
    func release() { for h in held.withLock({ $0 }) { h.finish(.closed) } }

    var send: InternetPath.Send {
        { [self] message, grant, signer throws(RelayError) in
            let id = device.deviceKeys.id
            guard let bytes = try? Base64URL.decode(message), bytes.prefix(16) == id.bytes,
                  let json = try? Sealed.open(
                      .command, hostID: KeyID(publicKey: hostSign.publicKey), deviceID: id,
                      sender: device.signing.publicKey, recipient: hostBox, sealed: Data(bytes.dropFirst(16)))
            else {
                Issue.record("an offer the host can't open")
                throw .refused(status: 400, message: "unreadable")
            }
            let request = Request(message: message, grant: grant, signer: signer.publicKey, json: json, at: .now)
            all.withLock { $0.append(request) }
            requests.append(request)
            let reply = script.withLock { $0.isEmpty ? .none : $0.removeFirst() }
            switch reply {
            case .none:
                return nil
            case .answer:
                return answer(request.attempt)
            case .late(let after):
                try? await Task.sleep(for: after)
                return answer(request.attempt)
            case .reject(let code):
                return seal(signal("rtc.reject", [
                    ("attempt", .string(Base64URL.encode(request.attempt))), ("code", .string(code)),
                ]), by: hostSign)
            case .unpaired(let enrollment):
                return seal(signal("unpaired", [("enrollment", .int(enrollment))]), by: hostSign)
            case .foreign:
                return answer(request.attempt, by: P256.Signing.PrivateKey())
            case .answerBy(let key):
                return answer(request.attempt, by: key)
            case .otherAttempt:
                return answer(Data(repeating: 0, count: 16))
            case .error(let error):
                throw error
            case .hang:
                let gate = Inbox<Void>()
                held.withLock { $0.append(gate) }
                _ = try? await gate.next()
                return nil
            }
        }
    }

    func answer(_ attempt: Data, by signer: P256.Signing.PrivateKey? = nil) -> String {
        seal(signal("rtc.answer", [("attempt", .string(Base64URL.encode(attempt))), ("ice", ice.jsonText)]), by: signer ?? hostSign)
    }

    func signal(_ t: String, _ fields: [(String, JSONText)]) -> Data {
        let head: [(String, JSONText)] = [
            ("t", .string(t)), ("id", .string(randomMessageID())), ("expires", .uint(unixNow() + 60)),
        ]
        return Data(JSONText.object(head + fields).serialized.utf8)
    }

    /// Seals `json` to the device as the host `signer`.
    func seal(_ json: Data, by signer: P256.Signing.PrivateKey) -> String {
        let sealed = try! Sealed.seal(
            .push, hostID: KeyID(publicKey: signer.publicKey), deviceID: device.deviceKeys.id, signer: signer,
            recipient: device.box.publicKey, payload: json)
        return Base64URL.encode(sealed)
    }
}

@Suite(.timeLimit(.minutes(1))) struct InternetPathTests {
    let deviceKeys = SoftwareDeviceKeys()
    let hostSign = P256.Signing.PrivateKey()
    let hostBox = P256.KeyAgreement.PrivateKey()
    let ice = try! Ice(json: Data(RtcVectors.shared.iceJSON.utf8))
    let enrollment: Int64 = 1_765_600_000_000

    func pairedHost() throws -> PairedHost {
        let g = try grant(host: hostSign, sender: deviceKeys.signing.publicKey, expires: unixNow() + 90 * 86_400)
        return PairedHost(key: hostSign.publicKey, name: "mac", boxKey: hostBox.publicKey,
                          discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), grant: g,
                          enrollment: enrollment)
    }

    func relay() -> FakeRelay { FakeRelay(hostSign: hostSign, hostBox: hostBox, device: deviceKeys, ice: ice) }

    func timing(
        expiry: Duration = .seconds(30), noAnswer: Duration = .seconds(20), again: Duration = .milliseconds(50)
    ) -> InternetTiming {
        var t = InternetTiming()
        t.expiry = expiry
        t.pairingExpiry = expiry
        t.noAnswer = noAnswer
        t.again = again
        t.retry = .milliseconds(100)
        t.maxRetry = .milliseconds(400)
        return t
    }

    /// The daemon's side of a device channel on `wire`, up to the welcome.
    func serve(_ wire: MemoryTransport) async throws {
        let h = try HostHandshake.respond(hostKey: hostSign, m1: try await wire.next())
        wire.push(h.m2)
        let channel = try h.finish(m3: try await wire.next(), check: .key(deviceKeys.signing.publicKey))
        _ = try channel.open(try await wire.next())  // hello
        let welcome = #"{"t":"welcome","host":{"name":"mac","version":"1"},"clock":1,"sessions":[]}"#
        wire.push(try channel.seal(Data(welcome.utf8)))
    }

    /// Opens the data channel of the attempt the next answer was applied to, and serves it.
    func connectNext(_ rtc: FakeRtc) async throws {
        let fake = try await rtc.begun.next()
        try await fake.waitApplied()
        fake.open.append("pair")
        try await serve(fake.wire)
    }

    func hello() -> Hello { Hello(app: .init(version: "t")) }

    @Test func anOfferIsAnsweredAndTheChannelRunsOverIt() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        // Only the pinned host's answer for this attempt counts.
        relay.reply(.foreign, .otherAttempt, .answer)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let host = try pairedHost()
        let seen = Mutex<[InternetProgress]>([])
        async let connected = path.connect(to: host, keys: deviceKeys.deviceKeys, hello: hello()) { p in
            seen.withLock { $0.append(p) }
        }

        let request = try await relay.requests.next()
        // Under the host's grant, signed by the device.
        #expect(request.grant == host.grant && request.signer.sec1 == deviceKeys.signing.publicKey.sec1)
        let offer = request.fields
        #expect(offer["t"] as? String == "rtc.offer" && offer["enrollment"] as? Int64 == enrollment)
        #expect(request.attempt.count == 16)
        let expires = offer["expires"] as! UInt64
        #expect(expires > unixNow() + 25 && expires <= unixNow() + 30)
        #expect(try Ice(object: offer["ice"]!) == ice)
        #expect(offer["reply"] == nil)

        let fake = try await rtc.begun.next()
        try await fake.waitApplied()
        let (applied, within) = fake.applied.withLock { $0! }
        #expect(applied == ice)
        #expect(within <= .seconds(10) && within > .seconds(9), "10 s after the answer")
        fake.open.append("host 8.8.8.8:1 -> host 8.8.4.4:2")
        try await serve(fake.wire)
        let c = try await connected
        #expect(c.path == .internet("host 8.8.8.8:1 -> host 8.8.4.4:2"))
        #expect(c.address == nil, "an internet path is no last address")
        #expect(seen.withLock { $0 } == [.offered, .answered])
        // The same attempt three times, each with an id of its own.
        let all = relay.all.withLock { $0 }
        #expect(all.count == 3 && Set(all.map(\.attempt)).count == 1 && Set(all.map(\.id)).count == 3)
        #expect(rtc.attempts.withLock { $0.count } == 1)
        await c.session.close()
        #expect(path.openCount == 0)
    }

    @Test func withoutAnAnswerTheOfferGoesAgainThenTheMacDidntAnswer() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        var t = timing(expiry: .seconds(3), noAnswer: .milliseconds(300), again: .milliseconds(100))
        t.minimumLeft = .milliseconds(500)
        let path = InternetPath(rtc: rtc, timing: t, send: relay.send)
        let seen = Mutex<[InternetProgress]>([])
        let host = try pairedHost()
        await #expect(throws: ConnectionError.noAnswer) {
            try await path.connect(to: host, keys: deviceKeys.deviceKeys, hello: hello()) { p in
                seen.withLock { $0.append(p) }
            }
        }
        #expect(seen.withLock { $0 } == [.offered, .noAnswerYet])
        // Repeats of one attempt: the same attempt and ice, each with a new id. None in the
        // last seconds, when an answer couldn't be applied anyway.
        let all = relay.all.withLock { $0 }
        #expect(all.count >= 8 && all.count <= 16, "\(all.count) requests")
        #expect(Set(all.map(\.id)).count == all.count && Set(all.map(\.attempt)).count == 1)
        #expect(try all.allSatisfy { try Ice(object: $0.fields["ice"]!) == ice })
        let last = try #require(all.last?.at)
        #expect(last - all[0].at < .milliseconds(1700))
        #expect(rtc.attempts.withLock { $0.count } == 1)
        #expect(rtc.attempts.withLock { $0[0].closedWith.withLock { $0 } } == .noAnswer)
        #expect(path.openCount == 0)
    }

    @Test func aLateAnswerIsUsed() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.none, .none, .none, .answer)
        let path = InternetPath(rtc: rtc, timing: timing(noAnswer: .milliseconds(150), again: .milliseconds(100)), send: relay.send)
        let seen = Mutex<[InternetProgress]>([])
        let host = try pairedHost()
        async let connected = path.connect(to: host, keys: deviceKeys.deviceKeys, hello: hello()) { p in
            seen.withLock { $0.append(p) }
        }
        try await connectNext(rtc)
        #expect(try await connected.path == .internet("pair"))
        #expect(seen.withLock { $0 } == [.offered, .noAnswerYet, .answered])
        #expect(relay.count == 4)
    }

    @Test func anAnswerTooCloseToTheExpiryStartsANewAttempt() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.late(.milliseconds(1600)), .answer)
        var t = timing(expiry: .seconds(6))
        t.minimumLeft = .milliseconds(4500)
        let path = InternetPath(rtc: rtc, timing: t, send: relay.send)
        let host = try pairedHost()
        async let connected = path.connect(to: host, keys: deviceKeys.deviceKeys, hello: hello())
        let first = try await relay.requests.next().attempt
        // Not applied: that attempt closes, and a new one starts with a new id.
        let second = try await relay.requests.next().attempt
        #expect(second != first)
        let old = try await rtc.begun.next()
        #expect(old.applied.withLock { $0 } == nil && old.closedWith.withLock { $0 } != nil)
        try await connectNext(rtc)
        #expect(try await connected.path == .internet("pair"))
    }

    @Test func aChannelThatDoesntOpenAfterTheAnswerIsNoDirectPath() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.answer)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let host = try pairedHost()
        let keys = deviceKeys.deviceKeys
        let connected = Task { try await path.connect(to: host, keys: keys, hello: hello()) }
        let fake = try await rtc.begun.next()
        try await fake.waitApplied()
        fake.open.finish(.noDirectPath("no candidate pair answered"))
        await #expect(throws: ConnectionError.noDirectPath("no candidate pair answered")) { try await connected.value }
    }

    @Test(arguments: [
        ("busy", ConnectionError.network("the Mac is busy with other connections")),
        // Sealed with the pinned host key: the Mac's own word, as an `unpaired` would be.
        ("revoked", .unpaired(enrollment: nil)),
    ])
    func rejectionsEndTheAttempt(code: String, error: ConnectionError) async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.reject(code))
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let host = try pairedHost()
        await #expect(throws: error) { try await path.connect(to: host, keys: deviceKeys.deviceKeys, hello: hello()) }
        #expect(rtc.attempts.withLock { $0[0].closedWith.withLock { $0 } } == error)
        #expect(relay.count == 1)
    }

    /// A code this version doesn't know, or one for pairing, isn't the Mac's answer to a
    /// device: the offer goes again.
    @Test func rejectionsMustFitTheAttemptsMode() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.reject("pairing_closed"), .reject("later"), .answer)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let host = try pairedHost()
        async let connected = path.connect(to: host, keys: deviceKeys.deviceKeys, hello: hello())
        try await connectNext(rtc)
        #expect(try await connected.path == .internet("pair"))
        #expect(relay.count == 3)
    }

    @Test func anUnpairedReplyForTheEnrollmentHeldEndsTheAttempt() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        // One for an enrollment before this one is old news.
        relay.reply(.unpaired(enrollment - 1), .unpaired(enrollment))
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let host = try pairedHost()
        await #expect(throws: ConnectionError.unpaired(enrollment: enrollment)) {
            try await path.connect(to: host, keys: deviceKeys.deviceKeys, hello: hello())
        }
        #expect(relay.count == 2)
    }

    @Test func aHostWithoutAUsableGrantCantBeOffered() async throws {
        let relay = relay()
        let path = InternetPath(rtc: FakeRtc(ice: ice), timing: timing(), send: relay.send)
        var host = try pairedHost()
        _ = host.update(localOnly: true)
        await #expect(throws: ConnectionError.unexpected(ConnectionError.Reason.noGrant)) {
            try await path.connect(to: host, keys: deviceKeys.deviceKeys, hello: hello())
        }
        let none = PairedHost(key: hostSign.publicKey, name: "mac", boxKey: hostBox.publicKey, discoveryKey: nil, enrollment: enrollment)
        await #expect(throws: ConnectionError.unexpected(ConnectionError.Reason.noGrant)) {
            try await path.connect(to: none, keys: deviceKeys.deviceKeys, hello: hello())
        }
        #expect(relay.count == 0 && path.openCount == 0)
    }

    @Test func aMacOffTheRelayEndsTheAttemptAtOnce() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.error(.offline))
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let host = try pairedHost()
        await #expect(throws: ConnectionError.relay(.offline)) {
            try await path.connect(to: host, keys: deviceKeys.deviceKeys, hello: hello())
        }
        #expect(relay.count == 1 && path.openCount == 0)
        #expect(rtc.attempts.withLock { $0[0].closedWith.withLock { $0 } } == .relay(.offline))
    }

    /// A request that failed on the way may have reached the Mac: the same attempt goes again.
    @Test(arguments: [RelayError.network("timed out"), .noReply, .replayed, .malformed, .refused(status: 502, message: "")])
    func aFailedRequestIsSentAgain(error: RelayError) async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.error(error), .answer)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let host = try pairedHost()
        async let connected = path.connect(to: host, keys: deviceKeys.deviceKeys, hello: hello())
        try await connectNext(rtc)
        #expect(try await connected.path == .internet("pair"))
        #expect(rtc.attempts.withLock { $0.count } == 1 && relay.count == 2)
    }

    @Test(arguments: [RelayError.refused(status: 403, message: "bad grant"), .tooLarge, .badURL])
    func aRefusalEndsTheAttempt(error: RelayError) async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.error(error))
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let host = try pairedHost()
        await #expect(throws: ConnectionError.relay(error)) {
            try await path.connect(to: host, keys: deviceKeys.deviceKeys, hello: hello())
        }
        #expect(relay.count == 1 && path.openCount == 0)
    }

    @Test func aRateLimitedOfferWaitsForRetryAfter() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.error(.rateLimited(retryAfter: 1)), .answer)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let host = try pairedHost()
        async let connected = path.connect(to: host, keys: deviceKeys.deviceKeys, hello: hello())
        try await connectNext(rtc)
        #expect(try await connected.path == .internet("pair"))
        let times = relay.times
        #expect(times.count == 2 && times[1] - times[0] >= .seconds(1))
    }

    @Test func aRateLimitPastTheDeadlineEndsTheAttempt() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.error(.rateLimited(retryAfter: 600)))
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let host = try pairedHost()
        let result = await Task { try await path.connect(to: host, keys: deviceKeys.deviceKeys, hello: hello()) }.result
        guard case .failure(let error as ConnectionError) = result else {
            Issue.record("connected")
            return
        }
        #expect((error.retryAfter ?? 0) > 590, "\(error)")
        #expect(relay.count == 1)
    }

    @Test func aRetryAfterOnARepeatHoldsTheNextConnection() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.none, .error(.rateLimited(retryAfter: 600)))
        var t = timing(expiry: .seconds(3), noAnswer: .milliseconds(100), again: .milliseconds(100))
        t.minimumLeft = .milliseconds(500)
        let path = InternetPath(rtc: rtc, timing: t, send: relay.send)
        let host = try pairedHost()
        let keys = deviceKeys.deviceKeys
        // The first offer went out, so the attempt waits for its answer to its end.
        await #expect(throws: ConnectionError.noAnswer) { try await path.connect(to: host, keys: keys, hello: hello()) }
        #expect(relay.count == 2)
        // The next connection sends nothing before the time the gateway asked for.
        let second = await Task { try await path.connect(to: host, keys: keys, hello: hello()) }.result
        guard case .failure(let error as ConnectionError) = second else {
            Issue.record("connected")
            return
        }
        #expect((error.retryAfter ?? 0) > 590)
        #expect(relay.count == 2 && rtc.attempts.withLock { $0.count } == 1)
    }

    @Test func failingRequestsBackOff() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        for _ in 0..<40 { relay.reply(.error(.refused(status: 502, message: ""))) }
        var t = timing(expiry: .seconds(4), noAnswer: .zero)
        t.minimumLeft = .milliseconds(500)
        t.retry = .milliseconds(400)
        t.maxRetry = .milliseconds(800)
        let path = InternetPath(rtc: rtc, timing: t, send: relay.send)
        let host = try pairedHost()
        await #expect(throws: ConnectionError.noAnswer) {
            try await path.connect(to: host, keys: deviceKeys.deviceKeys, hello: hello())
        }
        // 2.5 s of requests, waiting 0.4, 0.8, 0.8 s (each ±25 %).
        let times = relay.times
        #expect(times.count >= 3 && times.count <= 5, "\(times.count) requests")
        for (a, b) in zip(times, times.dropFirst()) { #expect(b - a >= .milliseconds(290)) }
        for (a, b) in zip(times.dropFirst(), times.dropFirst(2)) { #expect(b - a >= .milliseconds(590)) }
    }

    @Test func theHandshakeEndsBeforeHello() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.answer)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let host = try pairedHost()
        let keys = deviceKeys.deviceKeys
        let opened = Task { () async throws -> ChannelSession.Opened in
            guard case .opened(let opened) = try await path.establish(to: host, keys: keys, kept: nil, progress: { _ in })
            else { throw ConnectionError.closed }
            return opened
        }
        let fake = try await rtc.begun.next()
        try await fake.waitApplied()
        fake.open.append("pair")
        let h = try HostHandshake.respond(hostKey: hostSign, m1: try await fake.wire.next())
        fake.wire.push(h.m2)
        let channel = try h.finish(m3: try await fake.wire.next(), check: .key(deviceKeys.signing.publicKey))
        // The winner is decided here: nothing more has been sent.
        let session = try await opened.value
        #expect(session.path == .internet("pair"))
        let read = Mutex(false)
        let wire = fake.wire
        let next = Task {
            let frame = try await wire.next()
            read.withLock { $0 = true }
            return frame
        }
        try await Task.sleep(for: .milliseconds(200))
        #expect(!read.withLock { $0 }, "nothing is sent before the winner is chosen")
        // The winner then sends hello, and takes the welcome.
        let connected = Task { try await ChannelSession.welcome(session, hello: hello()) }
        let sent = try #require(try channel.open(try await next.value))
        #expect(String(decoding: sent, as: UTF8.self).contains(#""t":"hello""#))
        let welcome = #"{"t":"welcome","host":{"name":"mac","version":"1"},"clock":1,"sessions":[]}"#
        fake.wire.push(try channel.seal(Data(welcome.utf8)))
        try await connected.value.session.close()
    }

    @Test func atMostEightAttemptsAreOpen() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        for _ in 0..<InternetPath.maxOpen { relay.reply(.hang) }
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let host = try pairedHost()
        let keys = deviceKeys.deviceKeys
        let tasks = (0..<InternetPath.maxOpen).map { _ in Task { try await path.connect(to: host, keys: keys, hello: hello()) } }
        while relay.count < InternetPath.maxOpen { try await Task.sleep(for: .milliseconds(5)) }
        #expect(path.openCount == InternetPath.maxOpen)
        await #expect(throws: ConnectionError.network(ConnectionError.Reason.tooManyAttempts)) {
            try await path.connect(to: host, keys: keys, hello: hello())
        }
        #expect(relay.count == InternetPath.maxOpen)
        for task in tasks { task.cancel() }
        relay.release()
        for task in tasks { _ = await task.result }
        #expect(path.openCount == 0)
    }

    // MARK: Pairing

    func pairingLink(ticket: Data, grantSender: P256.Signing.PublicKey? = nil) throws -> PairingLink {
        let g = try grant(
            host: hostSign, sender: grantSender ?? RelayMessage.pairRelayKey(ticket: ticket).publicKey, purpose: .pair,
            expires: unixNow() + 300)
        let link = "denrei://pair?v=2&host=\(KeyID(publicKey: hostSign.publicKey).text)&hk=\(Base64URL.encode(hostSign.publicKey.sec1))"
            + "&bk=\(Base64URL.encode(hostBox.publicKey.x963Representation))&t=\(Base64URL.encode(ticket))&g=\(g.dotted)"
        return try PairingLink(link)
    }

    func newTicket() -> Data { Data((0..<32).map { _ in UInt8.random(in: 0...255) }) }

    /// The daemon's side of a pairing on the attempt the next answer was applied to, up to
    /// `pair.host`.
    func servePairing(_ rtc: FakeRtc, ticket: Data, fake: FakeAttempt? = nil) async throws {
        let fake = if let fake { fake } else { try await rtc.begun.next() }
        try await fake.waitApplied()
        fake.open.append("pair")
        let h = try HostHandshake.respond(hostKey: hostSign, m1: try await fake.wire.next())
        fake.wire.push(h.m2)
        let channel = try h.finish(m3: try await fake.wire.next(), check: .ticket(ticket))
        _ = try await fake.wire.next()  // pair
        fake.wire.push(try channel.seal(Data(#"{"t":"pair.host","name":"mac"}"#.utf8)))
        _ = channel
    }

    @Test func aPairingOfferCarriesTheKeysAndAProofOfTheTicket() async throws {
        let ticket = newTicket()
        let link = try pairingLink(ticket: ticket)
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.answer)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        async let pairing = path.pair(link, keys: deviceKeys.deviceKeys, name: "phone", model: "t")

        let request = try await relay.requests.next()
        // Under the link's grant, signed with the ticket's relay key.
        #expect(request.grant == link.grant)
        #expect(request.signer.sec1 == RelayMessage.pairRelayKey(ticket: ticket).publicKey.sec1)
        let offer = request.fields
        #expect(offer["t"] as? String == "pair.offer" && offer["enrollment"] == nil && offer["reply"] == nil)
        #expect(offer["ticket"] as? String == Base64URL.encode(Data(SHA256.hash(data: ticket))))
        let signKey = try Base64URL.decode(offer["sign_key"] as! String)
        let boxKey = try Base64URL.decode(offer["box_key"] as! String)
        #expect(signKey == deviceKeys.signing.publicKey.x963Representation && signKey.count == 65)
        #expect(boxKey == deviceKeys.box.publicKey.x963Representation && boxKey.count == 65)
        // HMAC-SHA-256(T, "denrei-pair-offer/2" || attempt || sign_key || box_key).
        var mac = HMAC<SHA256>(key: SymmetricKey(data: ticket))
        mac.update(data: Data("denrei-pair-offer/2".utf8) + request.attempt + signKey + boxKey)
        #expect(try Base64URL.decode(offer["proof"] as! String) == Data(mac.finalize()))

        // The pairing handshake, then the pairing request, on the data channel.
        let fake = try await rtc.begun.next()
        try await fake.waitApplied()
        fake.open.append("pair")
        let h = try HostHandshake.respond(hostKey: hostSign, m1: try await fake.wire.next())
        fake.wire.push(h.m2)
        let channel = try h.finish(m3: try await fake.wire.next(), check: .ticket(ticket))
        let pair = try #require(try channel.open(try await fake.wire.next()))
        #expect(String(decoding: pair, as: UTF8.self).contains(#""t":"pair""#))
        // The daemon takes the request: its pair.host shows this path won the ticket.
        fake.wire.push(try channel.seal(Data(#"{"t":"pair.host","name":"my-mac"}"#.utf8)))
        let p = try await pairing
        #expect(p.words.count == 6 && p.hostName == "my-mac")
        await p.cancel()
        // Cancelled before Words match: said, and nothing waited for.
        let cancel = try #require(try channel.open(try await fake.wire.next()))
        #expect(try JSONSerialization.jsonObject(with: cancel) as? [String: AnyHashable] == ["t": "pair.confirm", "ok": false])
    }

    @Test func aPairingRejectionMustFitTheMode() async throws {
        let ticket = newTicket()
        let link = try pairingLink(ticket: ticket)
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        // `revoked` and `unpaired` are for paired devices.
        relay.reply(.reject("revoked"), .unpaired(enrollment), .reject("pairing_closed"))
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        await #expect(throws: ConnectionError.pairingRefused(MacText(ConnectionError.Reason.codeClosed))) {
            try await path.pair(link, keys: deviceKeys.deviceKeys, name: "phone", model: "t")
        }
        #expect(relay.count == 3)
    }

    @Test func aLinkWithoutAGrantDoesntPairOverTheInternet() async throws {
        let ticket = newTicket()
        let full = try pairingLink(ticket: ticket)
        let link = try PairingLink(
            "denrei://pair?v=2&host=\(full.hostID.text)&hk=\(Base64URL.encode(hostSign.publicKey.sec1))"
                + "&bk=\(Base64URL.encode(hostBox.publicKey.x963Representation))&t=\(Base64URL.encode(ticket))")
        let relay = relay()
        let path = InternetPath(rtc: FakeRtc(ice: ice), timing: timing(), send: relay.send)
        await #expect(throws: ConnectionError.self) {
            try await path.pair(link, keys: deviceKeys.deviceKeys, name: "phone", model: "t")
        }
        #expect(relay.count == 0)
    }

    @Test func aPairingGivenUpAfterItsOfferIsResumedWithTheSameAttempt() async throws {
        let ticket = newTicket()
        let link = try pairingLink(ticket: ticket)
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        let path = InternetPath(rtc: rtc, timing: timing(again: .seconds(5)), send: relay.send)
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t") }
        let offer = try await relay.requests.next()
        // The sheet closed: the Mac may hold the ticket for this attempt, so it stays open.
        first.cancel()
        _ = await first.result
        let fake = try await rtc.begun.next()
        #expect(fake.closedWith.withLock { $0 } == nil)
        // The same link again: the same attempt and ice, with a new message id.
        relay.reply(.answer)
        let second = Task { try await path.pair(link, keys: keys, name: "phone", model: "t") }
        let again = try await relay.requests.next()
        #expect(again.attempt == offer.attempt && again.id != offer.id)
        #expect(try Ice(object: again.fields["ice"]!) == ice)
        #expect(rtc.attempts.withLock { $0.count } == 1)
        try await servePairing(rtc, ticket: ticket, fake: fake)
        let p = try await second.value
        await p.cancel()
        // Used: the link takes no new attempt.
        await #expect(throws: InternetPath.newLinkNeeded(.sent)) {
            try await path.pair(link, keys: keys, name: "phone", model: "t")
        }
    }

    @Test func aRetryWaitsForTheCallItReplacesToKeepItsAttempt() async throws {
        let ticket = newTicket()
        let link = try pairingLink(ticket: ticket)
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        let path = InternetPath(rtc: rtc, timing: timing(again: .seconds(5)), send: relay.send)
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t") }
        let offer = try await relay.requests.next()
        // The first call is being given up and hasn't kept its attempt yet when a retry starts.
        let second = Mutex<Task<Pairing, any Error>?>(nil)
        let sentMeanwhile = Mutex<Int?>(nil)
        path.givingUpForTests.withLock {
            $0 = {
                second.withLock { $0 = Task { try await path.pair(link, keys: keys, name: "phone", model: "t") } }
                // The first call is cancelled: the wait runs apart from it.
                await Task { try? await Task.sleep(for: .milliseconds(200)) }.value
                sentMeanwhile.withLock { $0 = relay.count }
            }
        }
        first.cancel()
        _ = await first.result
        // The retry waited for the first call to settle, then resumed its attempt.
        #expect(sentMeanwhile.withLock { $0 } == 1)
        let retry = try #require(second.withLock { $0 })
        let again = try await relay.requests.next()
        #expect(again.attempt == offer.attempt)
        #expect(rtc.attempts.withLock { $0.count } == 1)
        // The ticket isn't spent: the retry, given up in turn, keeps the attempt, and a third
        // call resumes it.
        retry.cancel()
        _ = await retry.result
        let third = Task { try await path.pair(link, keys: keys, name: "phone", model: "t") }
        defer { third.cancel() }
        let resumed = try await relay.requests.next()
        #expect(resumed.attempt == offer.attempt)
        #expect(rtc.attempts.withLock { $0.count } == 1)
    }

    @Test func aRetryStartedWhileTheLastCallRunsReplacesIt() async throws {
        let ticket = newTicket()
        let link = try pairingLink(ticket: ticket)
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        let path = InternetPath(rtc: rtc, timing: timing(again: .seconds(5)), send: relay.send)
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t") }
        let offer = try await relay.requests.next()
        // Not cancelled by its caller: the new call ends it.
        let second = Task { try await path.pair(link, keys: keys, name: "phone", model: "t") }
        defer { second.cancel() }
        _ = await first.result
        let again = try await relay.requests.next()
        #expect(again.attempt == offer.attempt)
        #expect(rtc.attempts.withLock { $0.count } == 1)
    }

    @Test func aCallerGivenUpAlreadyLeavesTheRunningPairingAlone() async throws {
        let ticket = newTicket()
        let link = try pairingLink(ticket: ticket)
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        let path = InternetPath(rtc: rtc, timing: timing(again: .milliseconds(100)), send: relay.send)
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t") }
        defer { first.cancel() }
        _ = try await relay.requests.next()
        let late = await Task {
            withUnsafeCurrentTask { $0?.cancel() }
            return try await path.pair(link, keys: keys, name: "phone", model: "t")
        }.result
        guard case .failure(let error as ConnectionError) = late else {
            Issue.record("the cancelled call didn't fail")
            return
        }
        #expect(error == .closed)
        // The first call runs on, and pairs.
        relay.reply(.answer)
        try await servePairing(rtc, ticket: ticket)
        await (try await first.value).cancel()
    }

    @Test func anOfferHeldBackByTheHostsCooldownLeavesTheLinkUnspent() async throws {
        let ticket = newTicket()
        let link = try pairingLink(ticket: ticket)
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let keys = deviceKeys.deviceKeys
        // The host starts to cool down (another attempt's 429) after the offer was planned.
        path.postingForTests.withLock { $0 = { path.holdOffers(to: link.hostKey, for: 600) } }
        let first = await Task { try await path.pair(link, keys: keys, name: "phone", model: "t") }.result
        guard case .failure(let error as ConnectionError) = first else {
            Issue.record("the pairing didn't fail")
            return
        }
        #expect(error.retryAfter != nil)
        #expect(relay.count == 0)
        // Nothing went out: the link still waits for the cooldown, not for a new code.
        let again = await Task { try await path.pair(link, keys: keys, name: "phone", model: "t") }.result
        guard case .failure(let next as ConnectionError) = again else {
            Issue.record("the second pairing didn't fail")
            return
        }
        #expect(next.retryAfter != nil)
    }

    @Test func aTicketTakenWhileThePairingRunsLeavesNothingKept() async throws {
        let ticket = newTicket()
        let link = try pairingLink(ticket: ticket)
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        let path = InternetPath(rtc: rtc, timing: timing(again: .seconds(5)), send: relay.send)
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t") }
        _ = try await relay.requests.next()
        // The local path took the ticket before the internet path was given up.
        path.ticketTaken(link)
        first.cancel()
        _ = await first.result
        #expect(try await rtc.begun.next().closedWith.withLock { $0 } != nil)
        #expect(path.openCount == 0)
        await #expect(throws: InternetPath.newLinkNeeded(.sent)) {
            try await path.pair(link, keys: keys, name: "phone", model: "t")
        }
    }

    @Test func aPairingTheGatewayCouldntForwardKeepsItsLink() async throws {
        let ticket = newTicket()
        let link = try pairingLink(ticket: ticket)
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        // The Mac's relay connection is down: the gateway forwards nothing.
        relay.reply(.error(.offline))
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let keys = deviceKeys.deviceKeys
        await #expect(throws: ConnectionError.relay(.offline)) {
            try await path.pair(link, keys: keys, name: "phone", model: "t")
        }
        // Back: the same link is tried again, not refused as spent.
        relay.reply(.error(.offline))
        await #expect(throws: ConnectionError.relay(.offline)) {
            try await path.pair(link, keys: keys, name: "phone", model: "t")
        }
        #expect(relay.count == 2)
    }

    @Test func aPairingGivenUpAfterItsAnswerNeedsANewLink() async throws {
        let ticket = newTicket()
        let link = try pairingLink(ticket: ticket)
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.answer)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t") }
        let fake = try await rtc.begun.next()
        try await fake.waitApplied()
        // The app locked while the two sides were connecting.
        first.cancel()
        _ = await first.result
        #expect(fake.closedWith.withLock { $0 } != nil)
        await #expect(throws: InternetPath.newLinkNeeded(.interrupted)) {
            try await path.pair(link, keys: keys, name: "phone", model: "t")
        }
    }

    @Test func aPairingKeptPastItsDeadlineNeedsANewLink() async throws {
        let ticket = newTicket()
        let link = try pairingLink(ticket: ticket)
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        var t = timing(expiry: .seconds(2), again: .seconds(5))
        t.minimumLeft = .milliseconds(500)
        let path = InternetPath(rtc: rtc, timing: t, send: relay.send)
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t") }
        _ = try await relay.requests.next()
        first.cancel()
        _ = await first.result
        try await Task.sleep(for: .seconds(2.2))
        await #expect(throws: InternetPath.newLinkNeeded(.sent)) {
            try await path.pair(link, keys: keys, name: "phone", model: "t")
        }
        #expect(try await rtc.begun.next().closedWith.withLock { $0 } != nil)
        #expect(relay.count == 1 && path.openCount == 0)
    }

    @Test func aTicketTheLocalPathTookClosesAKeptAttempt() async throws {
        let ticket = newTicket()
        let link = try pairingLink(ticket: ticket)
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        let path = InternetPath(rtc: rtc, timing: timing(again: .seconds(5)), send: relay.send)
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t") }
        _ = try await relay.requests.next()
        first.cancel()
        _ = await first.result
        #expect(path.openCount == 1, "kept")
        path.ticketTaken(link)
        #expect(try await rtc.begun.next().closedWith.withLock { $0 } != nil)
        #expect(path.openCount == 0)
    }
}
