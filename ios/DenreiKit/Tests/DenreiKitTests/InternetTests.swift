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

/// What the daemon would see of the device's offers.
final class Offers: Sendable {
    let bodies = Inbox<PushBody>()
    let count = Mutex(0)
    /// What the gateway answers each POST with, in turn (then success); `hang` holds the
    /// answer until `release`.
    let answers = Mutex<[GatewayError?]>([])
    let times = Mutex<[ContinuousClock.Instant]>([])
    let hang = Mutex(false)
    /// One per held POST, in order.
    let held = Mutex<[Inbox<Void>]>([])

    init(answers: [GatewayError?] = [], hang: Bool = false) {
        self.answers.withLock { $0 = answers }
        self.hang.withLock { $0 = hang }
    }

    /// Lets every held POST answer.
    func release() { for h in held.withLock({ $0 }) { h.finish(.closed) } }
    /// Lets the held POST number `i` (from 0) answer.
    func release(_ i: Int) { held.withLock { $0[i] }.finish(.closed) }

    var post: InternetPath.Post {
        { [self] body throws(GatewayError) in
            count.withLock { $0 += 1 }
            times.withLock { $0.append(.now) }
            // The gate is there before the body is seen, so a test can release it at once.
            let gate = hang.withLock { $0 } ? Inbox<Void>() : nil
            if let gate { held.withLock { $0.append(gate) } }
            bodies.append(body)
            if let gate { _ = try? await gate.next() }
            let answer = answers.withLock { $0.isEmpty ? nil : $0.removeFirst() }
            if let answer { throw answer }
        }
    }
}

@Suite(.timeLimit(.minutes(1))) struct InternetPathTests {
    let deviceKeys = SoftwareDeviceKeys()
    let hostSign = P256.Signing.PrivateKey()
    let hostBox = P256.KeyAgreement.PrivateKey()
    let ice = try! Ice(json: Data(RtcVectors.shared.iceJSON.utf8))

    func pairedHost() throws -> PairedHost {
        let now = unixNow()
        var host = PairedHost(key: hostSign.publicKey, name: "mac", boxKey: hostBox.publicKey,
                              discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1_765_600_000_000)
        let b = binding(owner: hostSign.publicKey, app: "mac", topic: "com.example.denrei.mac", issued: now)
        let a = try Address.issue(owner: hostSign, binding: b, sender: deviceKeys.signing.publicKey, purpose: .peer,
                                  gen: 2, expires: now + 30 * 86_400)
        _ = host.update(hostPush: a, device: deviceKeys.signing.publicKey)
        return host
    }

    func timing(expiry: Duration = .seconds(30), noAnswer: Duration = .seconds(20), resend: Duration = .seconds(10)) -> InternetTiming {
        var t = InternetTiming()
        t.expiry = expiry
        t.pairingExpiry = expiry
        t.noAnswer = noAnswer
        t.resend = resend
        return t
    }

    /// Opens an offer as the daemon does: the request signed by the device, the message
    /// sealed to the host.
    func open(_ body: PushBody, signer: P256.Signing.PublicKey? = nil) throws -> [String: Any] {
        let r = try body.request.open(RequestBody.self, key: signer ?? deviceKeys.signing.publicKey, context: PushContext.request)
        #expect(r.kind == "sealed" && r.urgent == true && r.from == deviceKeys.deviceKeys.id.text)
        guard case .string(let text)? = r.payload else { throw DenreiError.malformed("payload") }
        let json = try Sealed.open(
            .command, hostID: KeyID(publicKey: hostSign.publicKey), deviceID: deviceKeys.deviceKeys.id,
            sender: deviceKeys.signing.publicKey, recipient: hostBox, sealed: Base64URL.decode(text))
        return try JSONSerialization.jsonObject(with: json) as! [String: Any]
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

    @Test func anOfferIsAnsweredAndTheChannelRunsOverIt() async throws {
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let host = try pairedHost()
        let reply = Signed(body: "e30", sig: "AA")
        let seen = Mutex<[InternetProgress]>([])
        async let connected = path.connect(
            to: host, keys: deviceKeys.deviceKeys, hello: Hello(app: .init(version: "t")), reply: reply
        ) { p in seen.withLock { $0.append(p) } }

        let body = try await offers.bodies.next()
        #expect(body.address == host.hostPush)
        let offer = try open(body)
        #expect(offer["t"] as? String == "rtc.offer")
        let attempt = try Base64URL.decode(offer["attempt"] as! String)
        #expect(attempt.count == 16)
        let expires = offer["expires"] as! UInt64
        #expect(expires > unixNow() + 25 && expires <= unixNow() + 30)
        #expect(try Ice(object: offer["ice"]!) == ice)
        #expect((offer["reply"] as? [String: String]) == ["body": "e30", "sig": "AA"])
        #expect(path.answers.count == 1)

        // Only the pinned host's answer for this attempt counts.
        let other = KeyID(publicKey: P256.Signing.PrivateKey().publicKey)
        #expect(!path.answers.deliver(.rtcAnswer(attempt: attempt, ice: ice), from: other))
        #expect(!path.answers.deliver(.rtcAnswer(attempt: Data(count: 16), ice: ice), from: host.id))
        #expect(!path.answers.deliver(.addressAck(slot: "mac", gen: 1), from: host.id))
        #expect(path.answers.deliver(.rtcAnswer(attempt: attempt, ice: ice), from: host.id))

        let fake = try await rtc.begun.next()
        while fake.applied.withLock({ $0 }) == nil { try await Task.sleep(for: .milliseconds(5)) }
        let (applied, within) = fake.applied.withLock { $0! }
        #expect(applied == ice)
        #expect(within <= .seconds(10) && within > .seconds(9), "10 s after the answer")
        fake.open.append("host 8.8.8.8:1 -> host 8.8.4.4:2")
        try await serve(fake.wire)
        let c = try await connected
        #expect(c.path == .internet("host 8.8.8.8:1 -> host 8.8.4.4:2"))
        #expect(c.address == nil, "an internet path is no last address")
        #expect(seen.withLock { $0 } == [.offered, .answered])
        // Done: the attempt is no longer pending.
        #expect(path.answers.count == 0)
        await c.session.close()
    }

    @Test func withoutAnAnswerTheOfferGoesAgainThenTheMacDidntAnswer() async throws {
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(
            rtc: rtc, timing: timing(expiry: .seconds(6), noAnswer: .milliseconds(300), resend: .milliseconds(300)),
            post: offers.post)
        let seen = Mutex<[InternetProgress]>([])
        let host = try pairedHost()
        await #expect(throws: ConnectionError.noAnswer) {
            try await path.connect(to: host, keys: deviceKeys.deviceKeys, hello: Hello(app: .init(version: "t"))) { p in
                seen.withLock { $0.append(p) }
            }
        }
        #expect(seen.withLock { $0 } == [.offered, .noAnswerYet])
        // Repeats of one attempt: the same attempt and ice, each with a new id. None in the
        // last seconds, when an answer couldn't be applied anyway.
        var ids = Set<String>()
        var attempts = Set<String>()
        let n = offers.count.withLock { $0 }
        #expect(n >= 3 && n <= 5, "\(n) offers")
        for _ in 0..<n {
            let offer = try open(try await offers.bodies.next())
            ids.insert(offer["id"] as! String)
            attempts.insert(offer["attempt"] as! String)
            #expect(try Ice(object: offer["ice"]!) == ice)
        }
        #expect(ids.count == n && attempts.count == 1)
        #expect(rtc.attempts.withLock { $0.count } == 1)
        #expect(rtc.attempts.withLock { $0[0].closedWith.withLock { $0 } } == .noAnswer)
        // Six seconds of waiting take a few events, not a spin.
        let wakeups = path.wakeups.withLock { $0 }
        #expect(wakeups < 40, "\(wakeups) wakeups")
    }

    @Test func aLateAnswerToAnOpenAttemptIsUsed() async throws {
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(
            rtc: rtc, timing: timing(expiry: .seconds(20), noAnswer: .milliseconds(100), resend: .seconds(5)), post: offers.post)
        let seen = Mutex<[InternetProgress]>([])
        let host = try pairedHost()
        async let connected = path.connect(to: host, keys: deviceKeys.deviceKeys, hello: Hello(app: .init(version: "t"))) { p in
            seen.withLock { $0.append(p) }
        }
        let attempt = try Base64URL.decode(try open(try await offers.bodies.next())["attempt"] as! String)
        _ = try await offers.bodies.next()  // the repeat, after "no answer yet"
        #expect(seen.withLock { $0 } == [.offered, .noAnswerYet])
        #expect(path.answers.deliver(.rtcAnswer(attempt: attempt, ice: ice), from: host.id))
        let fake = try await rtc.begun.next()
        while fake.applied.withLock({ $0 }) == nil { try await Task.sleep(for: .milliseconds(5)) }
        fake.open.append("pair")
        try await serve(fake.wire)
        #expect(try await connected.path == .internet("pair"))
    }

    @Test func anAnswerTooCloseToTheExpiryStartsANewAttempt() async throws {
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        var t = timing(expiry: .seconds(4), noAnswer: .seconds(10))
        t.minimumLeft = .milliseconds(3900)
        let path = InternetPath(rtc: rtc, timing: t, post: offers.post)
        let host = try pairedHost()
        async let connected = path.connect(to: host, keys: deviceKeys.deviceKeys, hello: Hello(app: .init(version: "t")))
        let first = try Base64URL.decode(try open(try await offers.bodies.next())["attempt"] as! String)
        try await Task.sleep(for: .milliseconds(200))
        #expect(path.answers.deliver(.rtcAnswer(attempt: first, ice: ice), from: host.id))
        // Not applied: that attempt closes, and a new one starts with a new id.
        let second = try Base64URL.decode(try open(try await offers.bodies.next())["attempt"] as! String)
        #expect(second != first)
        let old = try await rtc.begun.next()
        #expect(old.applied.withLock { $0 } == nil && old.closedWith.withLock { $0 } != nil)
        #expect(path.answers.deliver(.rtcAnswer(attempt: second, ice: ice), from: host.id))
        let fake = try await rtc.begun.next()
        while fake.applied.withLock({ $0 }) == nil { try await Task.sleep(for: .milliseconds(5)) }
        fake.open.append("pair")
        try await serve(fake.wire)
        #expect(try await connected.path == .internet("pair"))
    }

    @Test func aChannelThatDoesntOpenAfterTheAnswerIsNoDirectPath() async throws {
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let host = try pairedHost()
        let keys = deviceKeys.deviceKeys
        let connected = Task { try await path.connect(to: host, keys: keys, hello: Hello(app: .init(version: "t"))) }
        let attempt = try Base64URL.decode(try open(try await offers.bodies.next())["attempt"] as! String)
        #expect(path.answers.deliver(.rtcAnswer(attempt: attempt, ice: ice), from: host.id))
        let fake = try await rtc.begun.next()
        while fake.applied.withLock({ $0 }) == nil { try await Task.sleep(for: .milliseconds(5)) }
        fake.open.finish(.noDirectPath("no candidate pair answered"))
        await #expect(throws: ConnectionError.noDirectPath("no candidate pair answered")) { try await connected.value }
    }

    @Test(arguments: [
        ("busy", ConnectionError.network("the Mac is busy with other connections")),
        // Sealed with the pinned host key: the Mac's own word, as an `unpaired` would be.
        ("revoked", .unpaired(enrollment: nil)),
    ])
    func rejectionsEndTheAttempt(code: String, error: ConnectionError) async throws {
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let host = try pairedHost()
        let keys = deviceKeys.deviceKeys
        let connected = Task { try await path.connect(to: host, keys: keys, hello: Hello(app: .init(version: "t"))) }
        let attempt = try Base64URL.decode(try open(try await offers.bodies.next())["attempt"] as! String)
        #expect(path.answers.deliver(.rtcReject(attempt: attempt, code: code), from: host.id))
        await #expect(throws: error) { try await connected.value }
        #expect(rtc.attempts.withLock { $0[0].closedWith.withLock { $0 } } == error)
    }

    @Test func aHostWithoutAnAddressForThisDeviceCantBeOffered() async throws {
        let path = InternetPath(rtc: FakeRtc(ice: ice), timing: timing(), post: Offers().post)
        var host = try pairedHost()
        _ = host.hostPushGone(sig: host.hostPush!.sig)
        await #expect(throws: ConnectionError.self) {
            try await path.connect(to: host, keys: deviceKeys.deviceKeys, hello: Hello(app: .init(version: "t")))
        }
    }

    /// Answers the attempt of the next offer and serves the channel: the test's daemon.
    func answer(_ offers: Offers, _ rtc: FakeRtc, _ path: InternetPath, host: PairedHost) async throws -> Data {
        let attempt = try Base64URL.decode(try open(try await offers.bodies.next())["attempt"] as! String)
        #expect(path.answers.deliver(.rtcAnswer(attempt: attempt, ice: ice), from: host.id))
        let fake = try await rtc.begun.next()
        while fake.applied.withLock({ $0 }) == nil { try await Task.sleep(for: .milliseconds(5)) }
        fake.open.append("pair")
        try await serve(fake.wire)
        return attempt
    }

    @Test func aStalledPostDoesntHoldBackTheAnswer() async throws {
        let (rtc, offers) = (FakeRtc(ice: ice), Offers(hang: true))
        defer { offers.release() }
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let host = try pairedHost()
        let keys = deviceKeys.deviceKeys
        let connected = Task { try await path.connect(to: host, keys: keys, hello: Hello(app: .init(version: "t"))) }
        // The gateway passed the offer on, and its response is late: the answer is used.
        _ = try await answer(offers, rtc, path, host: host)
        #expect(try await connected.value.path == .internet("pair"))
    }

    @Test func aPostThatFailedMayHaveGoneOutSoTheAttemptWaits() async throws {
        let (rtc, offers) = (FakeRtc(ice: ice), Offers(answers: [.network("timed out")]))
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let host = try pairedHost()
        let keys = deviceKeys.deviceKeys
        let connected = Task { try await path.connect(to: host, keys: keys, hello: Hello(app: .init(version: "t"))) }
        try await Task.sleep(for: .milliseconds(200))
        _ = try await answer(offers, rtc, path, host: host)
        #expect(try await connected.value.path == .internet("pair"))
        #expect(rtc.attempts.withLock { $0.count } == 1)
    }

    @Test func aRateLimitedOfferWaitsForRetryAfter() async throws {
        let (rtc, offers) = (FakeRtc(ice: ice), Offers(answers: [.rateLimited(retryAfter: 1)]))
        let path = InternetPath(rtc: rtc, timing: timing(noAnswer: .milliseconds(100)), post: offers.post)
        let host = try pairedHost()
        let keys = deviceKeys.deviceKeys
        let connected = Task { try await path.connect(to: host, keys: keys, hello: Hello(app: .init(version: "t"))) }
        _ = try await offers.bodies.next()
        // Refused, so not sent: the same attempt goes again, after the second asked for.
        _ = try await answer(offers, rtc, path, host: host)
        #expect(try await connected.value.path == .internet("pair"))
        let times = offers.times.withLock { $0 }
        #expect(times.count >= 2 && times[1] - times[0] >= .seconds(1))
    }

    @Test func aRateLimitPastTheDeadlineEndsTheAttempt() async throws {
        let (rtc, offers) = (FakeRtc(ice: ice), Offers(answers: [.rateLimited(retryAfter: 600)]))
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let host = try pairedHost()
        await #expect(throws: ConnectionError.gateway(.rateLimited(retryAfter: 600))) {
            try await path.connect(to: host, keys: deviceKeys.deviceKeys, hello: Hello(app: .init(version: "t")))
        }
        #expect(ConnectionError.gateway(.rateLimited(retryAfter: 600)).retryAfter == 600)
    }

    @Test func aRetryAfterOnAResendHoldsTheNextConnection() async throws {
        let (rtc, offers) = (FakeRtc(ice: ice), Offers(answers: [nil, .rateLimited(retryAfter: 600)]))
        var t = timing(expiry: .seconds(3), noAnswer: .milliseconds(100), resend: .milliseconds(100))
        t.minimumLeft = .milliseconds(500)
        let path = InternetPath(rtc: rtc, timing: t, post: offers.post)
        let host = try pairedHost()
        let keys = deviceKeys.deviceKeys
        // The first offer went out, so the attempt waits for its answer to its end.
        await #expect(throws: ConnectionError.noAnswer) {
            try await path.connect(to: host, keys: keys, hello: Hello(app: .init(version: "t")))
        }
        #expect(offers.count.withLock { $0 } == 2)
        // The next connection sends nothing before the time the gateway asked for.
        let second = await Task { try await path.connect(to: host, keys: keys, hello: Hello(app: .init(version: "t"))) }.result
        guard case .failure(let error as ConnectionError) = second else {
            Issue.record("connected")
            return
        }
        #expect((error.retryAfter ?? 0) > 590)
        #expect(offers.count.withLock { $0 } == 2 && rtc.attempts.withLock { $0.count } == 1)
    }

    @Test func aRetryAfterOnAPostStillOnItsWayWhenTheAnswerCameCounts() async throws {
        let (rtc, offers) = (FakeRtc(ice: ice), Offers(answers: [nil, .rateLimited(retryAfter: 600)], hang: true))
        defer { offers.release() }
        let path = InternetPath(rtc: rtc, timing: timing(noAnswer: .milliseconds(100), resend: .seconds(10)), post: offers.post)
        let host = try pairedHost()
        let keys = deviceKeys.deviceKeys
        let connected = Task { try await path.connect(to: host, keys: keys, hello: Hello(app: .init(version: "t"))) }
        let attempt = try Base64URL.decode(try open(try await offers.bodies.next())["attempt"] as! String)
        offers.release(0)
        _ = try await offers.bodies.next()  // the resend, whose answer is late
        #expect(path.answers.deliver(.rtcAnswer(attempt: attempt, ice: ice), from: host.id))
        let fake = try await rtc.begun.next()
        while fake.applied.withLock({ $0 }) == nil { try await Task.sleep(for: .milliseconds(5)) }
        fake.open.append("pair")
        try await serve(fake.wire)
        try await connected.value.session.close()
        // The gateway answers the resend with 429 after the channel opened: it still holds
        // the next offer back.
        offers.release(1)
        try await Task.sleep(for: .milliseconds(100))
        let next = await Task { try await path.connect(to: host, keys: keys, hello: Hello(app: .init(version: "t"))) }.result
        guard case .failure(let error as ConnectionError) = next else {
            Issue.record("connected")
            return
        }
        #expect((error.retryAfter ?? 0) > 590)
        #expect(offers.count.withLock { $0 } == 2)
    }

    @Test func failingPostsBackOff() async throws {
        let failures = [GatewayError?](repeating: .refused(status: 502, message: ""), count: 20)
        let (rtc, offers) = (FakeRtc(ice: ice), Offers(answers: failures))
        var t = timing(expiry: .seconds(5), noAnswer: .zero, resend: .seconds(10))
        t.minimumLeft = .milliseconds(500)
        let path = InternetPath(rtc: rtc, timing: t, post: offers.post)
        let host = try pairedHost()
        await #expect(throws: ConnectionError.noAnswer) {
            try await path.connect(to: host, keys: deviceKeys.deviceKeys, hello: Hello(app: .init(version: "t")))
        }
        let times = offers.times.withLock { $0 }
        #expect(times.count >= 2 && times.count <= 4, "\(times.count) POSTs")
        for (a, b) in zip(times, times.dropFirst()) { #expect(b - a >= .milliseconds(990)) }
    }

    @Test(arguments: [GatewayError.unregistered, .refused(status: 403, message: "binding expired")])
    func aGoneAddressEndsTheAttempt(error: GatewayError) async throws {
        let (rtc, offers) = (FakeRtc(ice: ice), Offers(answers: [error]))
        let path = InternetPath(rtc: rtc, timing: timing(noAnswer: .milliseconds(100), resend: .milliseconds(100)), post: offers.post)
        let host = try pairedHost()
        await #expect(throws: ConnectionError.gateway(error)) {
            try await path.connect(to: host, keys: deviceKeys.deviceKeys, hello: Hello(app: .init(version: "t")))
        }
        #expect(offers.count.withLock { $0 } == 1)
        #expect(path.answers.count == 0)
    }

    @Test func theHandshakeEndsBeforeHello() async throws {
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let host = try pairedHost()
        let keys = deviceKeys.deviceKeys
        let opened = Task { () async throws -> ChannelSession.Opened in
            guard case .opened(let opened) = try await path.establish(to: host, keys: keys, reply: nil, kept: nil, progress: { _ in })
            else { throw ConnectionError.closed }
            return opened
        }
        let attempt = try Base64URL.decode(try open(try await offers.bodies.next())["attempt"] as! String)
        #expect(path.answers.deliver(.rtcAnswer(attempt: attempt, ice: ice), from: host.id))
        let fake = try await rtc.begun.next()
        while fake.applied.withLock({ $0 }) == nil { try await Task.sleep(for: .milliseconds(5)) }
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
        let connected = Task { try await ChannelSession.welcome(session, hello: Hello(app: .init(version: "t"))) }
        let hello = try #require(try channel.open(try await next.value))
        #expect(String(decoding: hello, as: UTF8.self).contains(#""t":"hello""#))
        let welcome = #"{"t":"welcome","host":{"name":"mac","version":"1"},"clock":1,"sessions":[]}"#
        fake.wire.push(try channel.seal(Data(welcome.utf8)))
        try await connected.value.session.close()
    }

    @Test func rejectionsMustFitTheAttemptsMode() throws {
        let answers = InternetAnswers()
        let host = KeyID(publicKey: hostSign.publicKey)
        let device = Data(repeating: 1, count: 16)
        let pairing = Data(repeating: 2, count: 16)
        _ = try answers.open(host: hostSign.publicKey, mode: .device, attempt: device)
        _ = try answers.open(host: hostSign.publicKey, mode: .pairing, attempt: pairing)
        #expect(!answers.deliver(.rtcReject(attempt: device, code: "pairing_closed"), from: host))
        #expect(!answers.deliver(.rtcReject(attempt: pairing, code: "revoked"), from: host))
        #expect(!answers.deliver(.rtcReject(attempt: device, code: "later"), from: host))
        #expect(answers.deliver(.rtcReject(attempt: device, code: "revoked"), from: host))
        #expect(answers.deliver(.rtcReject(attempt: pairing, code: "pairing_closed"), from: host))
        #expect(answers.deliver(.rtcReject(attempt: pairing, code: "busy"), from: host))
        #expect(answers.deliver(.rtcReject(attempt: device, code: "busy"), from: host))
        // An unknown code drops the message as it is read.
        var replay = ReplayGuard()
        let now = unixNow()
        let json = Data(JSONText.object([
            ("t", .string("rtc.reject")), ("id", .string(Base64URL.encode(Data(repeating: 7, count: 16)))),
            ("expires", .uint(now + 60)), ("attempt", .string(Base64URL.encode(device))), ("code", .string("later")),
        ]).serialized.utf8)
        #expect(Signal.parse(json, now: now, replay: &replay) == nil)
    }

    @Test func atMostEightAttemptsArePending() throws {
        let answers = InternetAnswers()
        for i in 0..<8 { _ = try answers.open(host: hostSign.publicKey, mode: .device, attempt: Data(repeating: UInt8(i), count: 16)) }
        #expect(throws: ConnectionError.self) {
            try answers.open(host: hostSign.publicKey, mode: .device, attempt: Data(repeating: 9, count: 16))
        }
    }

    // MARK: Pairing

    func pairingLink(ticket: Data, expires: UInt64? = nil) throws -> PairingLink {
        let now = unixNow()
        let b = binding(owner: hostSign.publicKey, app: "mac", topic: "com.example.denrei.mac", issued: now)
        let pa = try Address.issue(
            owner: hostSign, binding: b, sender: PushBytes.pairPushKey(ticket: ticket).publicKey, purpose: .pair, gen: 1,
            expires: expires ?? now + 300)
        let link = "denrei://pair?v=2&host=\(KeyID(publicKey: hostSign.publicKey).text)&hk=\(Base64URL.encode(hostSign.publicKey.sec1))"
            + "&bk=\(Base64URL.encode(hostBox.publicKey.x963Representation))&t=\(Base64URL.encode(ticket))&pa=\(pa.body).\(pa.sig)"
        return try PairingLink(link)
    }

    @Test func aPairingOfferCarriesTheKeysAndAProofOfTheTicket() async throws {
        let ticket = Data((0..<32).map { _ in UInt8.random(in: 0...255) })
        let link = try pairingLink(ticket: ticket)
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let reply = Signed(body: "e30", sig: "AAAA")
        async let pairing = path.pair(link, keys: deviceKeys.deviceKeys, name: "phone", model: "t", reply: reply)

        let body = try await offers.bodies.next()
        // Sent with the link's pairing address, signed with the pairing push key.
        #expect(body.address == link.pairingAddress)
        let offer = try open(body, signer: PushBytes.pairPushKey(ticket: ticket).publicKey)
        #expect(offer["t"] as? String == "pair.offer")
        #expect(offer["ticket"] as? String == Base64URL.encode(Data(SHA256.hash(data: ticket))))
        let signKey = try Base64URL.decode(offer["sign_key"] as! String)
        let boxKey = try Base64URL.decode(offer["box_key"] as! String)
        #expect(signKey == deviceKeys.signing.publicKey.x963Representation && signKey.count == 65)
        #expect(boxKey == deviceKeys.box.publicKey.x963Representation && boxKey.count == 65)
        let attempt = try Base64URL.decode(offer["attempt"] as! String)
        // HMAC-SHA-256(T, "denrei-pair-offer/1" || attempt || sign_key || box_key || SHA-256(reply)).
        var mac = HMAC<SHA256>(key: SymmetricKey(data: ticket))
        mac.update(data: Data("denrei-pair-offer/1".utf8) + attempt + signKey + boxKey)
        mac.update(data: Data(SHA256.hash(data: Data("e30.AAAA".utf8))))
        #expect(try Base64URL.decode(offer["proof"] as! String) == Data(mac.finalize()))
        #expect((offer["reply"] as? [String: String]) == ["body": "e30", "sig": "AAAA"])
        // The answer opens with the link's host key, before the host is paired.
        #expect(path.answers.pairingKey(for: link.hostID.text)?.rawRepresentation == hostSign.publicKey.rawRepresentation)

        #expect(path.answers.deliver(.rtcAnswer(attempt: attempt, ice: ice), from: link.hostID))
        let fake = try await rtc.begun.next()
        while fake.applied.withLock({ $0 }) == nil { try await Task.sleep(for: .milliseconds(5)) }
        fake.open.append("pair")
        // The pairing handshake, then the pairing request, on the data channel.
        let h = try HostHandshake.respond(hostKey: hostSign, m1: try await fake.wire.next())
        fake.wire.push(h.m2)
        let channel = try h.finish(m3: try await fake.wire.next(), check: .ticket(ticket))
        let request = try #require(try channel.open(try await fake.wire.next()))
        #expect(String(decoding: request, as: UTF8.self).contains(#""t":"pair""#))
        // No addresses before the host is paired.
        #expect(!String(decoding: request, as: UTF8.self).contains(#""push""#))
        // The daemon takes the request: its pair.host shows this path won the ticket.
        fake.wire.push(try channel.seal(Data(#"{"t":"pair.host","name":"my-mac"}"#.utf8)))
        let p = try await pairing
        #expect(p.words.count == 6 && p.hostName == "my-mac")
        await p.cancel()
        // Cancelled before Words match: said, and nothing waited for.
        let cancel = try #require(try channel.open(try await fake.wire.next()))
        #expect(try JSONSerialization.jsonObject(with: cancel) as? [String: AnyHashable] == ["t": "pair.confirm", "ok": false])
    }

    @Test func aPairingGivenUpAfterItsOfferIsResumedWithTheSameAttempt() async throws {
        let ticket = Data((0..<32).map { _ in UInt8.random(in: 0...255) })
        let link = try pairingLink(ticket: ticket)
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let reply = Signed(body: "e30", sig: "AAAA")
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) }
        let sender = PushBytes.pairPushKey(ticket: ticket).publicKey
        let offer = try open(try await offers.bodies.next(), signer: sender)
        // The sheet closed: the Mac may hold the ticket for this attempt, so it stays open.
        first.cancel()
        _ = await first.result
        let fake = try await rtc.begun.next()
        #expect(fake.closedWith.withLock { $0 } == nil)
        // The same link again: the same attempt and ice, with a new message id.
        let second = Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) }
        let again = try open(try await offers.bodies.next(), signer: sender)
        #expect(again["attempt"] as? String == offer["attempt"] as? String)
        #expect(again["id"] as? String != offer["id"] as? String)
        #expect(try Ice(object: again["ice"]!) == ice)
        #expect(rtc.attempts.withLock { $0.count } == 1)
        let attempt = try Base64URL.decode(offer["attempt"] as! String)
        #expect(path.answers.deliver(.rtcAnswer(attempt: attempt, ice: ice), from: link.hostID))
        while fake.applied.withLock({ $0 }) == nil { try await Task.sleep(for: .milliseconds(5)) }
        fake.open.append("pair")
        let h = try HostHandshake.respond(hostKey: hostSign, m1: try await fake.wire.next())
        fake.wire.push(h.m2)
        let channel = try h.finish(m3: try await fake.wire.next(), check: .ticket(ticket))
        _ = try await fake.wire.next()  // pair
        fake.wire.push(try channel.seal(Data(#"{"t":"pair.host","name":"mac"}"#.utf8)))
        let p = try await second.value
        await p.cancel()
        // Used: the link takes no new attempt.
        await #expect(throws: InternetPath.newLinkNeeded(.sent)) {
            try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply)
        }
    }

    @Test func aResumedPairingIgnoresTheEarlierPost() async throws {
        let ticket = Data((0..<32).map { _ in UInt8.random(in: 0...255) })
        let link = try pairingLink(ticket: ticket)
        let (rtc, offers) = (FakeRtc(ice: ice), Offers(hang: true))
        defer { offers.release() }
        let path = InternetPath(rtc: rtc, timing: timing(noAnswer: .milliseconds(100), resend: .milliseconds(100)), post: offers.post)
        let reply = Signed(body: "e30", sig: "AAAA")
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) }
        _ = try await offers.bodies.next()
        first.cancel()
        _ = await first.result
        let second = Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) }
        defer { second.cancel() }
        _ = try await offers.bodies.next()
        // The first POST ends now: it isn't the resumed attempt's, whose POST is still on its way.
        offers.release(0)
        try await Task.sleep(for: .milliseconds(500))
        #expect(offers.count.withLock { $0 } == 2)
    }

    @Test func aRetryWaitsForTheCallItReplacesToKeepItsAttempt() async throws {
        let ticket = Data((0..<32).map { _ in UInt8.random(in: 0...255) })
        let link = try pairingLink(ticket: ticket)
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let reply = Signed(body: "e30", sig: "AAAA")
        let keys = deviceKeys.deviceKeys
        let sender = PushBytes.pairPushKey(ticket: ticket).publicKey
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) }
        let offer = try open(try await offers.bodies.next(), signer: sender)
        // The first call is being given up and hasn't kept its attempt yet when a retry starts.
        let second = Mutex<Task<Pairing, any Error>?>(nil)
        let postedMeanwhile = Mutex<Int?>(nil)
        path.givingUpForTests.withLock {
            $0 = {
                second.withLock { $0 = Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) } }
                // The first call is cancelled: the wait runs apart from it.
                await Task { try? await Task.sleep(for: .milliseconds(200)) }.value
                postedMeanwhile.withLock { $0 = offers.count.withLock { $0 } }
            }
        }
        first.cancel()
        _ = await first.result
        // The retry waited for the first call to settle, then resumed its attempt.
        #expect(postedMeanwhile.withLock { $0 } == 1)
        let retry = try #require(second.withLock { $0 })
        let again = try open(try await offers.bodies.next(), signer: sender)
        #expect(again["attempt"] as? String == offer["attempt"] as? String)
        #expect(rtc.attempts.withLock { $0.count } == 1)
        // The ticket isn't spent: the retry, given up in turn, keeps the attempt, and a third
        // call resumes it.
        retry.cancel()
        _ = await retry.result
        let ended = Mutex(false)
        let third = Task {
            defer { ended.withLock { $0 = true } }
            return try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply)
        }
        defer { third.cancel() }
        while offers.count.withLock({ $0 }) < 3, !ended.withLock({ $0 }) { try await Task.sleep(for: .milliseconds(5)) }
        try #require(!ended.withLock { $0 }, "the third call was refused")
        let resumed = try open(try await offers.bodies.next(), signer: sender)
        #expect(resumed["attempt"] as? String == offer["attempt"] as? String)
        #expect(rtc.attempts.withLock { $0.count } == 1)
    }

    @Test func aRetryStartedWhileTheLastCallRunsReplacesIt() async throws {
        let ticket = Data((0..<32).map { _ in UInt8.random(in: 0...255) })
        let link = try pairingLink(ticket: ticket)
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let reply = Signed(body: "e30", sig: "AAAA")
        let keys = deviceKeys.deviceKeys
        let sender = PushBytes.pairPushKey(ticket: ticket).publicKey
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) }
        let offer = try open(try await offers.bodies.next(), signer: sender)
        // Not cancelled by its caller: the new call ends it.
        let second = Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) }
        defer { second.cancel() }
        _ = await first.result
        let again = try open(try await offers.bodies.next(), signer: sender)
        #expect(again["attempt"] as? String == offer["attempt"] as? String)
        #expect(rtc.attempts.withLock { $0.count } == 1)
    }

    @Test func aCallerGivenUpAlreadyLeavesTheRunningPairingAlone() async throws {
        let ticket = Data((0..<32).map { _ in UInt8.random(in: 0...255) })
        let link = try pairingLink(ticket: ticket)
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let reply = Signed(body: "e30", sig: "AAAA")
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) }
        defer { first.cancel() }
        let offer = try open(try await offers.bodies.next(), signer: PushBytes.pairPushKey(ticket: ticket).publicKey)
        let late = await Task {
            withUnsafeCurrentTask { $0?.cancel() }
            return try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply)
        }.result
        guard case .failure(let error as ConnectionError) = late else {
            Issue.record("the cancelled call didn't fail")
            return
        }
        #expect(error == .closed)
        // The first call runs on, and pairs.
        let fake = try await rtc.begun.next()
        #expect(path.answers.deliver(.rtcAnswer(attempt: try Base64URL.decode(offer["attempt"] as! String), ice: ice), from: link.hostID))
        for _ in 0..<400 where fake.applied.withLock({ $0 }) == nil { try await Task.sleep(for: .milliseconds(5)) }
        try #require(fake.applied.withLock { $0 } != nil, "the first call no longer takes the answer")
        fake.open.append("pair")
        let h = try HostHandshake.respond(hostKey: hostSign, m1: try await fake.wire.next())
        fake.wire.push(h.m2)
        let channel = try h.finish(m3: try await fake.wire.next(), check: .ticket(ticket))
        _ = try await fake.wire.next()  // pair
        fake.wire.push(try channel.seal(Data(#"{"t":"pair.host","name":"mac"}"#.utf8)))
        await (try await first.value).cancel()
    }

    @Test func anOfferHeldBackByTheHostsCooldownLeavesTheLinkUnspent() async throws {
        let ticket = Data((0..<32).map { _ in UInt8.random(in: 0...255) })
        let link = try pairingLink(ticket: ticket)
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let reply = Signed(body: "e30", sig: "AAAA")
        let keys = deviceKeys.deviceKeys
        // The host starts to cool down (another attempt's 429) after the offer was planned.
        path.postingForTests.withLock { $0 = { path.holdOffers(to: link.hostKey, for: 600) } }
        let first = await Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) }.result
        guard case .failure(let error as ConnectionError) = first else {
            Issue.record("the pairing didn't fail")
            return
        }
        #expect(error.retryAfter != nil)
        #expect(offers.count.withLock { $0 } == 0)
        // Nothing went out: the link still waits for the cooldown, not for a new code.
        let again = await Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) }.result
        guard case .failure(let next as ConnectionError) = again else {
            Issue.record("the second pairing didn't fail")
            return
        }
        #expect(next.retryAfter != nil)
    }

    @Test func aTicketTakenWhileThePairingRunsLeavesNothingKept() async throws {
        let ticket = Data((0..<32).map { _ in UInt8.random(in: 0...255) })
        let link = try pairingLink(ticket: ticket)
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let reply = Signed(body: "e30", sig: "AAAA")
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) }
        _ = try await offers.bodies.next()
        // The local path took the ticket before the internet path was given up.
        path.ticketTaken(link)
        first.cancel()
        _ = await first.result
        #expect(try await rtc.begun.next().closedWith.withLock { $0 } != nil)
        #expect(path.answers.count == 0)
        await #expect(throws: InternetPath.newLinkNeeded(.sent)) {
            try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply)
        }
    }

    @Test func aPairingGivenUpAfterItsAnswerNeedsANewLink() async throws {
        let ticket = Data((0..<32).map { _ in UInt8.random(in: 0...255) })
        let link = try pairingLink(ticket: ticket)
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let reply = Signed(body: "e30", sig: "AAAA")
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) }
        let offer = try open(try await offers.bodies.next(), signer: PushBytes.pairPushKey(ticket: ticket).publicKey)
        #expect(path.answers.deliver(.rtcAnswer(attempt: try Base64URL.decode(offer["attempt"] as! String), ice: ice), from: link.hostID))
        let fake = try await rtc.begun.next()
        while fake.applied.withLock({ $0 }) == nil { try await Task.sleep(for: .milliseconds(5)) }
        // The app locked while the two sides were connecting.
        first.cancel()
        _ = await first.result
        #expect(fake.closedWith.withLock { $0 } != nil)
        await #expect(throws: InternetPath.newLinkNeeded(.interrupted)) {
            try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply)
        }
    }

    @Test func aPairingKeptPastItsDeadlineNeedsANewLink() async throws {
        let ticket = Data((0..<32).map { _ in UInt8.random(in: 0...255) })
        let link = try pairingLink(ticket: ticket)
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        var t = timing(expiry: .seconds(2))
        t.minimumLeft = .milliseconds(500)
        let path = InternetPath(rtc: rtc, timing: t, post: offers.post)
        let reply = Signed(body: "e30", sig: "AAAA")
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) }
        _ = try await offers.bodies.next()
        first.cancel()
        _ = await first.result
        try await Task.sleep(for: .seconds(2.2))
        await #expect(throws: InternetPath.newLinkNeeded(.sent)) {
            try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply)
        }
        #expect(try await rtc.begun.next().closedWith.withLock { $0 } != nil)
        #expect(offers.count.withLock { $0 } == 1 && path.answers.count == 0)
    }

    @Test func aTicketTheLocalPathTookClosesAKeptAttempt() async throws {
        let ticket = Data((0..<32).map { _ in UInt8.random(in: 0...255) })
        let link = try pairingLink(ticket: ticket)
        let (rtc, offers) = (FakeRtc(ice: ice), Offers())
        let path = InternetPath(rtc: rtc, timing: timing(), post: offers.post)
        let reply = Signed(body: "e30", sig: "AAAA")
        let keys = deviceKeys.deviceKeys
        let first = Task { try await path.pair(link, keys: keys, name: "phone", model: "t", reply: reply) }
        _ = try await offers.bodies.next()
        first.cancel()
        _ = await first.result
        path.ticketTaken(link)
        #expect(try await rtc.begun.next().closedWith.withLock { $0 } != nil)
        #expect(path.answers.count == 0)
    }

    @Test func aPairingAddressThatDoesntFitIsntUsed() throws {
        let ticket = Data(repeating: 3, count: 32)
        let expired = try pairingLink(ticket: ticket, expires: unixNow() - 1)
        #expect(throws: SealedPush.Failure.noAddress) {
            try SealedPush.toPairing(Data("{}".utf8), link: expired, keys: deviceKeys.deviceKeys)
        }
        // An address for another ticket's key.
        let other = try pairingLink(ticket: Data(repeating: 4, count: 32))
        let mixed = try PairingLink(
            "denrei://pair?v=2&host=\(other.hostID.text)&hk=\(Base64URL.encode(hostSign.publicKey.sec1))"
                + "&bk=\(Base64URL.encode(hostBox.publicKey.x963Representation))&t=\(Base64URL.encode(ticket))"
                + "&pa=\(other.pairingAddress!.body).\(other.pairingAddress!.sig)")
        #expect(throws: SealedPush.Failure.noAddress) {
            try SealedPush.toPairing(Data("{}".utf8), link: mixed, keys: deviceKeys.deviceKeys)
        }
    }
}
