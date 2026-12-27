import CryptoKit
@testable import DenreiKit
import Foundation
import Network
import Synchronization
import Testing
@testable import Denrei

/// The app's side as unpairing sees it: one paired host, offline.
@MainActor
final class FakeHosts: UnpairHosts {
    let device = SoftwareDeviceKeys()
    let hostKey = P256.Signing.PrivateKey()
    let hostBox = P256.KeyAgreement.PrivateKey()
    var hosts: [HostConnection] = []

    init() {
        let host = PairedHost(key: hostKey.publicKey, name: "mac", boxKey: hostBox.publicKey,
                              discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1_765_600_000_000)
        hosts = [HostConnection(host: host, keys: device.deviceKeys)]
    }

    var connection: HostConnection { hosts[0] }
    func host(_ id: String) -> HostConnection? { hosts.first { $0.id == id } }
    func deviceKeys() throws -> DeviceKeys { device.deviceKeys }

    /// The Mac's grant for this device on the relay, lasting `lasting` seconds.
    func grant(lasting: UInt64 = 86_400) throws -> Signed {
        try Self.grant(host: hostKey, sender: device.signing.publicKey, expires: unixNow() + lasting)
    }

    nonisolated static func grant(
        host: P256.Signing.PrivateKey, sender: P256.Signing.PublicKey, purpose: GrantPurpose = .peer, expires: UInt64
    ) throws -> Signed {
        try Signed.seal(
            .object([
                ("v", .uint(1)), ("host", .string(Base64URL.encode(host.publicKey.sec1))),
                ("sender", .string(Base64URL.encode(sender.sec1))), ("purpose", .string(purpose.rawValue)),
                ("expires", .uint(expires)),
            ]), signer: host, context: RelayContext.grant)
    }
}

/// Timing tests of `withDeadline`, one at a time: one holds the main actor, which would make
/// another's timer late.
@Suite(.serialized) @MainActor
struct DeadlineTests {
    @Test func theDeadlineCountsFromTheStart() async {
        let clock = ContinuousClock()
        let start = clock.now
        let result = await withDeadline(.seconds(1), fallback: 0) {
            // Holds the main actor for a second before it suspends, so the timer gets it late.
            let end = clock.now + .seconds(1)
            while clock.now < end {}
            try? await Task.sleep(for: .seconds(10))
            return 1
        }
        #expect(result == 0)
        #expect(clock.now - start < .milliseconds(1600), "not a second more after the work let go")
    }

    @Test func theDeadlineDoesntWaitForWorkThatIgnoresCancellation() async {
        let clock = ContinuousClock()
        let start = clock.now
        let result = await withDeadline(.milliseconds(100), fallback: 0) {
            // Blocks a thread off the main actor, and can't be cancelled.
            await Task.detached { _ = usleep(2_000_000) }.value
            return 1
        }
        #expect(result == 0)
        #expect(clock.now - start < .seconds(1))
    }

    @Test func workThatEndsPastTheDeadlineGetsTheFallback() async {
        let result = await withDeadline(.milliseconds(100), fallback: 0) {
            // Holds the main actor past the deadline, and ends before the timer gets it.
            let clock = ContinuousClock()
            let end = clock.now + .milliseconds(300)
            while clock.now < end {}
            return 1
        }
        #expect(result == 0)
    }

    @Test func backgroundWorkHasADeadline() async {
        let clock = ContinuousClock()
        let start = clock.now
        let result = await withDeadline(.milliseconds(100), fallback: 0) {
            try? await Task.sleep(for: .seconds(10))
            return 1
        }
        #expect(result == 0)
        #expect(clock.now - start < .seconds(5))
    }
}

/// A daemon on 127.0.0.1 for one paired device: on each channel it answers the handshake,
/// sends `welcome` once `hello` arrives, and keeps what the device sent.
nonisolated final class LoopbackDaemon: Sendable {
    struct Closed: Error {}
    /// An accepted connection. (`NWConnection` is thread-safe but not marked `Sendable`.)
    struct Accepted: @unchecked Sendable { let nw: NWConnection }

    private let listener: NWListener
    let port: NWEndpoint.Port
    let welcome: Data
    /// Per channel: the messages the device sent, and whether the channel has ended.
    final class Channels: Sendable {
        let list = Mutex<[(messages: [[String: JSONValue]], ended: Bool)]>([])
        func withLock<R>(_ body: (inout [(messages: [[String: JSONValue]], ended: Bool)]) -> R) -> R {
            list.withLock { body(&$0) }
        }
    }
    let channels = Channels()

    /// What a command is answered with, in place of `ok`: nil for `ok`.
    typealias Answer = @Sendable ([String: JSONValue]) -> [String: JSONValue]?
    /// What is sent ahead of a command's result (events it caused).
    typealias Ahead = @Sendable ([String: JSONValue]) -> [Data]

    /// With `answering`, the daemon also sends `caught_up` after the welcome and answers
    /// every command `ok` or as `answer` says, sending `replay` between the welcome and `caught_up` and `afterCaughtUp` right
    /// after `caught_up`.
    init(
        hostKey: P256.Signing.PrivateKey, device: P256.Signing.PublicKey, welcome: Data, answering: Bool = false,
        replay: [Data] = [], afterCaughtUp: [Data] = [], ahead: Ahead? = nil,
        answer: Answer? = nil, unpaired: Int64? = nil
    ) async throws {
        self.welcome = welcome
        let params = NWParameters.tcp
        params.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
        listener = try NWListener(using: params)
        let (ready, readyNow) = AsyncStream<Bool>.makeStream()
        let channels = channels
        listener.newConnectionHandler = { nw in
            let accepted = Accepted(nw: nw)
            Task {
                await Self.serve(
                    accepted, hostKey: hostKey, device: device, welcome: welcome, answering: answering,
                    replay: replay, afterCaughtUp: afterCaughtUp, ahead: ahead, answer: answer, unpaired: unpaired,
                    channels: channels)
            }
        }
        listener.stateUpdateHandler = { state in
            switch state {
            case .ready: readyNow.yield(true)
            case .failed: readyNow.yield(false)
            default: break
            }
        }
        listener.start(queue: DispatchQueue(label: "denrei.test.daemon"))
        var states = ready.makeAsyncIterator()
        guard await states.next() == true, let port = listener.port else { throw Closed() }
        self.port = port
    }

    deinit { listener.cancel() }

    var endpoint: NWEndpoint { .hostPort(host: "127.0.0.1", port: port) }

    private static func serve(
        _ accepted: Accepted, hostKey: P256.Signing.PrivateKey, device: P256.Signing.PublicKey, welcome: Data,
        answering: Bool, replay: [Data], afterCaughtUp: [Data], ahead: Ahead?, answer: Answer?, unpaired: Int64?,
        channels: Channels
    ) async {
        let nw = accepted.nw
        nw.start(queue: DispatchQueue(label: "denrei.test.daemon.connection"))
        let index = channels.withLock { $0.append((messages: [], ended: false)); return $0.count - 1 }
        defer {
            nw.cancel()
            channels.withLock { $0[index].ended = true }
        }
        do {
            let h = try HostHandshake.respond(hostKey: hostKey, m1: try await frame(nw))
            send(nw, h.m2)
            let channel = try h.finish(m3: try await frame(nw), check: .key(device))
            while true {
                guard let plain = try channel.open(try await frame(nw)), !plain.isEmpty,
                      let message = try? JSONDecoder().decode([String: JSONValue].self, from: plain)
                else { continue }
                channels.withLock { $0[index].messages.append(message) }
                // A revoked device's channel: `unpaired` in place of welcome, and nothing more.
                if message["t"] == .string("hello"), let unpaired {
                    send(nw, try channel.seal(Data(#"{"t":"unpaired","enrollment":\#(unpaired)}"#.utf8)))
                    continue
                }
                // The device unpaired itself: acknowledged, and the channel ends.
                if message["t"] == .string("unpaired") {
                    send(nw, try channel.seal(Data(#"{"t":"unpaired.ack","enrollment":1765600000000}"#.utf8)))
                    try? await Task.sleep(for: .milliseconds(50))
                    return
                }
                if message["t"] == .string("hello") {
                    send(nw, try channel.seal(welcome))
                    if answering {
                        for message in replay { send(nw, try channel.seal(message)) }
                        send(nw, try channel.seal(Data(#"{"t":"caught_up"}"#.utf8)))
                        for message in afterCaughtUp { send(nw, try channel.seal(message)) }
                    }
                }
                if answering, message["t"] == .string("cmd"), case .string(let id)? = message["id"] {
                    var result: [String: JSONValue] = ["t": .string("result"), "id": .string(id), "ok": .bool(true)]
                    if let fields = answer?(message) { result.merge(fields) { $1 } }
                    for event in ahead?(message) ?? [] { send(nw, try channel.seal(event)) }
                    send(nw, try channel.seal(JSONEncoder().encode(result)))
                }
            }
        } catch {}
    }

    private static func frame(_ nw: NWConnection) async throws -> Data {
        let header = try await read(nw, 4)
        let length = try LocalFrame.length(header: header)
        return length == 0 ? Data() : try await read(nw, length)
    }

    private static func read(_ nw: NWConnection, _ count: Int) async throws -> Data {
        try await withCheckedThrowingContinuation { k in
            nw.receive(minimumIncompleteLength: count, maximumLength: count) { data, _, _, error in
                if let error { k.resume(throwing: error) } else if let data, data.count == count {
                    k.resume(returning: data)
                } else {
                    k.resume(throwing: Closed())
                }
            }
        }
    }

    private static func send(_ nw: NWConnection, _ payload: Data) {
        nw.send(content: try? LocalFrame.encode(payload), completion: .idempotent)
    }

    /// The channels so far.
    var count: Int { channels.withLock { $0.count } }
    func ended(_ index: Int) -> Bool { channels.withLock { $0.count > index && $0[index].ended } }
    func commands(on index: Int, op: String) -> [[String: JSONValue]] {
        channels.withLock { $0.count > index ? $0[index].messages : [] }.filter { $0["op"] == .string(op) }
    }
    /// What the device sent on channel `index`.
    func messages(on index: Int) -> [[String: JSONValue]] {
        channels.withLock { $0.count > index ? $0[index].messages : [] }
    }
}

/// Waits until `condition` holds, for up to `limit`.
@MainActor
func eventually(_ limit: Duration = .seconds(10), _ condition: () -> Bool) async -> Bool {
    let end = ContinuousClock.now + limit
    while !condition() {
        if ContinuousClock.now >= end { return false }
        try? await Task.sleep(for: .milliseconds(20))
    }
    return true
}

/// A session of a Mac without a channel, told what that Mac says: each message, and the session in
/// its `welcome`, as JSON.
@MainActor
extension SessionModel {
    /// The Macs, which have the sessions' core.
    private static var macs: [FakeHosts] = []

    static func told(_ session: String) throws -> SessionModel {
        let mac = FakeHosts()
        macs.append(mac)
        mac.connection.demo([welcome([session])])
        return try #require(mac.connection.sessions.values.first)
    }

    private static func welcome(_ sessions: [String], gaps: String = "{}") -> Data {
        Data(#"{"t":"welcome","host":{"name":"mac"},"clock":1,"gaps":\#(gaps),"sessions":[\#(sessions.joined(separator: ","))]}"#.utf8)
    }

    /// `live`: after `caught_up`, not from the replay before.
    func apply(_ event: String, live: Bool) {
        if live, !host.caughtUp { caughtUp() }
        host.demo([Data(event.utf8)])
    }

    func welcomed(_ session: String) { host.demo([Self.welcome([session])]) }
    func caughtUp() { host.demo([Data(#"{"t":"caught_up"}"#.utf8)]) }
    /// A welcome that doesn't list it.
    func markClosed() { host.demo([Self.welcome([])]) }
    /// One whose history the Mac no longer has: it begins anew.
    func reset(_ session: String) { host.demo([Self.welcome([session], gaps: #"{"\#(id)":"reset"}"#)]) }

    /// No answer came to it. False: the Mac was seen to have it.
    @discardableResult
    func promptUnanswered(_ attempt: PromptAttempt, draft: String = "") -> Bool {
        did(CoreCall("unanswered", ["id": attempt.commandID, "draft": draft])) ?? false
    }

    func promptRefused(_ attempt: PromptAttempt) { does(CoreCall("refused", ["id": attempt.commandID])) }

    /// The composer takes what Send Again asked for.
    func resending(_ request: ResendRequest) {
        resendRequest = nil
        does(CoreCall("resending", ["id": request.commandID, "text": request.text]))
    }

    /// What became of the instruction the row shows, as the row is now.
    func delivery(of row: TimelineItem) -> Delivery? { items.first { $0.id == row.id }?.delivery }
    func failure(of command: String) -> FailedPrompt? { items.first { $0.commandID == command }?.failure }
}
