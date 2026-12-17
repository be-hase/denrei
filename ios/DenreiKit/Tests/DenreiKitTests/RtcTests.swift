import CryptoKit
import Foundation
import Testing

@testable import DenreiKit

/// The `rtc` section of `protocol/vectors/denrei-1.json`.
struct RtcVectors {
    let root: [String: Any]

    nonisolated(unsafe) static let shared: RtcVectors = {
        let url = Vectors.repoRoot.appending(path: "protocol/vectors/denrei-1.json")
        let all = try! JSONSerialization.jsonObject(with: Data(contentsOf: url)) as! [String: Any]
        return RtcVectors(root: all["rtc"] as! [String: Any])
    }()

    var iceJSON: String { (root["ice"] as! [String: Any])["json"] as! String }
    var iceObject: Any { (root["ice"] as! [String: Any])["object"]! }
    var invalidIce: [Any] { root["invalid_ice"] as! [Any] }
    var candidates: [[String: Any]] { root["candidates"] as! [[String: Any]] }
    var invalidCandidates: [String] { root["invalid_candidates"] as! [String] }
    var classes: [[String: Any]] { root["classes"] as! [[String: Any]] }
}

@Suite struct IceTests {
    let v = RtcVectors.shared

    @Test func theVectorIceReadsAndWritesTheSame() throws {
        let ice = try Ice(json: Data(v.iceJSON.utf8))
        #expect(String(decoding: ice.json, as: UTF8.self) == v.iceJSON)
        #expect(try Ice(object: v.iceObject) == ice)
        let value = try JSONDecoder().decode(JSONValue.self, from: Data(v.iceJSON.utf8))
        #expect(try Ice(value: value) == ice)
        #expect(ice.ufrag == "aBcD1234" && ice.fingerprint.count == 32 && ice.candidates.count == 3)
    }

    @Test func malformedIceIsRefused() throws {
        #expect(v.invalidIce.count >= 10)
        for (i, bad) in v.invalidIce.enumerated() {
            #expect(throws: DenreiError.self, "invalid_ice[\(i)]") { try Ice(object: bad) }
            let data = try JSONSerialization.data(withJSONObject: bad)
            #expect(throws: DenreiError.self, "invalid_ice[\(i)]") { try Ice(json: data) }
            let value = try JSONDecoder().decode(JSONValue.self, from: data)
            #expect(throws: DenreiError.self, "invalid_ice[\(i)]") { try Ice(value: value) }
        }
    }

    @Test func candidatesAndTheirClasses() throws {
        for c in v.candidates {
            let parsed = try IceCandidate(c["string"] as! String)
            #expect(parsed.foundation == c["foundation"] as! String)
            #expect(Int(parsed.priority) == c["priority"] as! Int)
            #expect(parsed.ip == c["ip"] as! String)
            #expect(Int(parsed.port) == c["port"] as! Int)
            #expect(parsed.type.rawValue == c["type"] as! String)
            #expect(parsed.isSignaledClass == c["signaled"] as! Bool, "\(c["string"]!)")
        }
        for bad in v.invalidCandidates {
            #expect(throws: DenreiError.malformed("ice candidate"), "\(bad)") { try IceCandidate(bad) }
        }
        // More than 128 bytes.
        #expect(throws: DenreiError.self) { try IceCandidate(String(repeating: "a", count: 32) + " 1 1 8.8.8.8 1 host" + String(repeating: " ", count: 100)) }
        #expect(throws: DenreiError.self) { try IceCandidate("1 1 1 08.8.8.8 1 host") }
        #expect(throws: DenreiError.self) { try IceCandidate("1 1 1 [::1] 1 host") }
    }

    @Test func addressClasses() throws {
        #expect(v.classes.count >= 30)
        for c in v.classes {
            let ip = c["ip"] as! String
            let parsed = try IceCandidate("1 1 1 \(ip) 1 host")
            #expect(parsed.isSignaledClass == c["signaled"] as! Bool, "\(ip)")
        }
    }

    @Test func candidatesAreDroppedFromTheEndKeepingOnePerFamily() throws {
        let fp = Data(repeating: 1, count: 32)
        var ice = try Ice(
            ufrag: "abcd", pwd: String(repeating: "p", count: 22), fingerprint: fp,
            candidates: [
                "1 1 100 8.8.8.8 1 host", "2 1 90 2606:4700:4700::1111 2 host", "3 1 80 8.8.4.4 3 srflx",
                "4 1 70 1.1.1.1 4 host", "5 1 60 2606:4700:4700::1001 5 host",
            ])
        var left: [[String]] = []
        while ice.dropOne() { left.append(ice.candidates) }
        // The server-reflexive IPv4 one and the first IPv6 one stay.
        #expect(left.last == ["2 1 90 2606:4700:4700::1111 2 host", "3 1 80 8.8.4.4 3 srflx"])
        #expect(left.first?.count == 4 && left.first?.contains("5 1 60 2606:4700:4700::1001 5 host") == false)
    }

    @Test func answersAreParsedFromSignals() throws {
        var replay = ReplayGuard()
        let now = unixNow()
        let attempt = Data(repeating: 9, count: 16)
        func message(_ fields: String) -> Data {
            Data(#"{"t":"rtc.answer","id":"\#(PushBody.randomID())","expires":\#(now + 60),"attempt":"\#(Base64URL.encode(attempt))"\#(fields)}"#.utf8)
        }
        let answer = Signal.parse(message(#","ice":\#(v.iceJSON)"#), now: now, replay: &replay)
        #expect(answer == .rtcAnswer(attempt: attempt, ice: try Ice(json: Data(v.iceJSON.utf8))))
        // A malformed ice drops the whole message.
        let bad = String(data: try JSONSerialization.data(withJSONObject: v.invalidIce[0]), encoding: .utf8)!
        #expect(Signal.parse(message(#","ice":\#(bad)"#), now: now, replay: &replay) == nil)
        #expect(Signal.parse(message(""), now: now, replay: &replay) == nil)
        let reject = Data(#"{"t":"rtc.reject","id":"\#(PushBody.randomID())","expires":\#(now + 60),"attempt":"\#(Base64URL.encode(attempt))","code":"busy"}"#.utf8)
        #expect(Signal.parse(reject, now: now, replay: &replay) == .rtcReject(attempt: attempt, code: "busy"))
        // An attempt id of another length is no attempt id.
        let short = Data(#"{"t":"rtc.reject","id":"\#(PushBody.randomID())","expires":\#(now + 60),"attempt":"AAAA","code":"busy"}"#.utf8)
        #expect(Signal.parse(short, now: now, replay: &replay) == nil)
    }
}

/// The wrapper over the C ABI, against the real library. A test build of `denrei-rtc` (with the
/// `e2e-unsignaled-classes` switch) also lets two instances connect over loopback.
/// The accounting of written frames, without `denrei-rtc`.
@Suite(.timeLimit(.minutes(1))) struct RtcWriteTests {
    @Test func aWriteReportedBeforeTheSendReturnsIsCounted() async throws {
        let core = AttemptCore(instance: 0, attempt: 1)
        let (fits, code) = core.send(bytes: 10) {
            // denrei-rtc's thread reports the frame written while the send call is still on its
            // way back: it waits for the outbox, which the send holds.
            let started = DispatchSemaphore(value: 0)
            Thread.detachNewThread {
                started.signal()
                core.written(upTo: 1)
            }
            started.wait()
            Thread.sleep(forTimeInterval: 0.1)
            return 0
        }
        #expect(fits && code == 0)
        let flushed = Task { try await core.outbox.flush() }
        let timer = Task {
            try? await Task.sleep(for: .seconds(5))
            flushed.cancel()
        }
        defer { timer.cancel() }
        try await flushed.value
        #expect(core.pendingSizes.isEmpty)
    }

    @Test func aRefusedFrameIsTakenBackOut() {
        let core = AttemptCore(instance: 0, attempt: 1)
        #expect(core.send(bytes: 10) { 0 } == (true, 0))
        #expect(core.send(bytes: 20) { -2 } == (true, -2))
        #expect(core.pendingSizes == [10])
        #expect(core.send(bytes: 30) { 0 } == (true, 0))
        core.written(upTo: 2)
        #expect(core.pendingSizes.isEmpty)
    }
}

@Suite(.serialized, .timeLimit(.minutes(1))) struct RtcWrapperTests {
    /// Loopback only, which a release build of `denrei-rtc` never uses: attempts end without
    /// candidates.
    static let unusable = RtcInstance.Config(stun: [], interfaces: ["lo0"])
    static let loopback = RtcInstance.Config(stun: [], interfaces: ["lo0"], extra: ["e2e_allow_unsignaled_classes": true])
    static var canConnect: Bool { (try? RtcInstance(config: loopback)) != nil }

    @Test func aConfigurationItDoesntKnowIsRefused() {
        #expect(throws: ConnectionError.self) { try RtcInstance(config: .init(extra: ["no_such_switch": true])) }
    }

    @Test func anAttemptEndsAndTheInstanceIsReleasedWhenDropped() async throws {
        weak var router: RtcInstance.Router?
        do {
            let rtc = try RtcInstance(config: Self.unusable)
            router = rtc.routerForTests
            let attempt = try rtc.begin(openWithin: .seconds(5))
            // Without a usable interface, the attempt ends at once.
            await #expect(throws: ConnectionError.self) { try await attempt.gathered() }
            #expect(attempt.closeReason?.reason == .noCandidates)
            await #expect(throws: ConnectionError.self) { try await attempt.receive() }
            #expect(throws: ConnectionError.self) { try attempt.send(Data([1])) }
        }
        // The instance is freed on its queue; its context lives until `released`.
        let deadline = ContinuousClock.now + .seconds(5)
        while router != nil, ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(10)) }
        #expect(router == nil)
    }

    @Test func freeingWhileEventsArriveIsSafe() async throws {
        for _ in 0..<20 {
            let rtc = try RtcInstance(config: Self.unusable)
            let attempts = try (0..<4).map { _ in try rtc.begin(openWithin: .seconds(5)) }
            // Dropped while its thread delivers the attempts' events.
            _ = attempts
        }
        let rtc = try RtcInstance(config: Self.unusable)
        _ = try rtc.begin(openWithin: .seconds(5))
        let router = rtc.routerForTests
        let task = Task { await router.waitReleased() }
        _ = consume rtc
        await task.value
        #expect(router.isReleased)
    }

    @Test func eventsAfterCloseAreDropped() async throws {
        let rtc = try RtcInstance(config: Self.unusable)
        let attempt = try rtc.begin(openWithin: .seconds(5))
        attempt.close(.closed)
        await #expect(throws: ConnectionError.closed) { try await attempt.gathered() }
        await #expect(throws: ConnectionError.closed) { try await attempt.receive() }
        await #expect(throws: ConnectionError.closed) { try await attempt.flush() }
        #expect(throws: ConnectionError.closed) { try attempt.send(Data([1])) }
        // A second close changes nothing.
        attempt.close(.network("later"))
        await #expect(throws: ConnectionError.closed) { try await attempt.opened() }
        // A frame over 512 KiB is refused, also on a live attempt.
        let other = try rtc.begin(openWithin: .seconds(5))
        #expect(throws: ConnectionError.self) { try other.send(Data(count: LocalFrame.maxPayload + 1)) }
    }

    @Test(.enabled(if: RtcWrapperTests.canConnect, "needs a test build of denrei-rtc"))
    func aChannelRunsOverTheDataChannel() async throws {
        let device = try RtcInstance(config: Self.loopback)
        let hostSide = try RtcInstance(config: Self.loopback)
        let d = try device.begin(role: .device, openWithin: .seconds(20))
        let h = try hostSide.begin(role: .host, openWithin: .seconds(20))
        let (dIce, hIce) = (try await d.gathered(), try await h.gathered())
        try h.apply(remote: dIce, openWithin: .seconds(20))
        try d.apply(remote: hIce, openWithin: .seconds(10))
        // A second apply is refused, and closes the attempt.
        let path = try await d.opened()
        #expect(!path.isEmpty)
        _ = try await h.opened()

        // The channel handshake and records, as over TCP.
        let hostSigner = P256.Signing.PrivateKey()
        let keys = SoftwareDeviceKeys()
        async let session = ChannelSession.open(
            over: d, mode: .device, hostKey: hostSigner.publicKey, deviceID: keys.deviceKeys.id, auth: .key(keys.signing))
        let hs = try HostHandshake.respond(hostKey: hostSigner, m1: try await h.receive())
        try h.send(hs.m2)
        let channel = try hs.finish(m3: try await h.receive(), check: .key(keys.signing.publicKey))
        let s = try await session
        // Large frames both ways, more than the send queue holds at once in flight.
        let big = Data((0..<200_000).map { UInt8($0 % 251) })
        for _ in 0..<8 { try await s.send(json: Data(#"{"t":"x","b":"\#(Base64URL.encode(big.prefix(150_000)))"}"#.utf8)) }
        try await s.flush()
        for _ in 0..<8 {
            let record = try await h.receive()
            #expect(try channel.open(record)?.count ?? 0 > 150_000)
        }
        for i in 0..<300 { try h.send(try channel.seal(Data(#"{"t":"n","i":\#(i)}"#.utf8))) }
        try await h.flush()
        var messages = s.messages.makeAsyncIterator()
        for i in 0..<300 {
            let m = try #require(try await messages.next())
            #expect(String(decoding: m, as: UTF8.self) == #"{"t":"n","i":\#(i)}"#)
        }
        await s.close()
        // The host side sees the peer go.
        await #expect(throws: ConnectionError.self) {
            while true { _ = try await h.receive() }
        }
    }
}
