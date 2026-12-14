import CryptoKit
import Foundation
import Network
import Testing

@testable import RCAKit

/// A TCP listener on the loopback interface, standing in for the daemon.
final class LoopbackListener: @unchecked Sendable {
    /// An accepted connection, not started yet. (`NWConnection` is thread-safe but not
    /// marked `Sendable`.)
    struct Accepted: @unchecked Sendable {
        let nw: NWConnection
    }

    private let listener: NWListener
    let accepted = Inbox<Accepted>()
    let port: NWEndpoint.Port

    init() async throws {
        let params = NWParameters.tcp
        params.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
        listener = try NWListener(using: params)
        listener.newConnectionHandler = { [accepted] in accepted.append(Accepted(nw: $0)) }
        let ready = Inbox<Void>()
        listener.stateUpdateHandler = { state in
            switch state {
            case .ready: ready.append(())
            case .failed(let error): ready.finish(.network(error.localizedDescription))
            default: break
            }
        }
        listener.start(queue: DispatchQueue(label: "rca.test.listener"))
        try await ready.next()
        port = try #require(listener.port)
    }

    deinit { listener.cancel() }

    var endpoint: NWEndpoint { .hostPort(host: "127.0.0.1", port: port) }

    /// The next connection, as a transport.
    func transport() async throws -> TCPTransport {
        TCPTransport(try await accepted.next().nw)
    }

    /// The next connection, raw, for writing bytes the transport wouldn't.
    func raw() async throws -> NWConnection {
        let nw = try await accepted.next().nw
        nw.start(queue: DispatchQueue(label: "rca.test.raw"))
        return nw
    }
}

@Suite(.timeLimit(.minutes(1))) struct LocalTransportTests {
    @Test func framesTravelBothWays() async throws {
        let listener = try await LoopbackListener()
        async let client = TCPTransport.connect(to: listener.endpoint)
        let server = try await listener.transport()
        let device = try await client
        let big = Data((0..<300_000).map { UInt8(truncatingIfNeeded: $0) })
        for payload in [Data("m1".utf8), Data(), big] {
            try device.send(payload)
            #expect(try await server.receive() == payload)
            try server.send(payload)
            #expect(try await device.receive() == payload)
        }
        try await device.flush()
        server.close(.closed)
        await #expect(throws: ConnectionError.disconnected) { try await device.receive() }
        #expect(throws: ConnectionError.disconnected, "a write after the end is refused") { try device.send(Data()) }
    }

    @Test func anOversizedFrameEndsTheConnection() async throws {
        let listener = try await LoopbackListener()
        async let client = TCPTransport.connect(to: listener.endpoint)
        let server = try await listener.raw()
        let device = try await client
        let header = Data([0x00, 0x08, 0x00, 0x01])  // 512 KiB + 1
        server.send(content: header, completion: .idempotent)
        await #expect(throws: ConnectionError.channel(.tooLarge)) { try await device.receive() }
        server.cancel()
    }

    @Test func aRefusedConnectionFails() async throws {
        let port: NWEndpoint.Port
        do {
            let listener = try await LoopbackListener()
            port = listener.port
        }
        try await Task.sleep(for: .milliseconds(100))
        await #expect(throws: ConnectionError.self) {
            try await TCPTransport.connect(to: .hostPort(host: "127.0.0.1", port: port), timeout: .seconds(2))
        }
    }

    @Test func connectsAndPairsAtAnAddress() async throws {
        let hostSigner = P256.Signing.PrivateKey()
        let boxKey = P256.KeyAgreement.PrivateKey().publicKey
        let device = SoftwareDeviceKeys()
        let listener = try await LoopbackListener()
        let host = PairedHost(
            key: hostSigner.publicKey, name: "mac", boxKey: boxKey, discoveryKey: Data(repeating: 1, count: 32))

        async let connected = ChannelSession.connect(
            to: host, keys: device.deviceKeys, hello: Hello(app: .init(version: "test")), at: listener.endpoint)
        let server = try await listener.transport()
        let h = try HostHandshake.respond(hostKey: hostSigner, m1: try await server.receive())
        try server.send(h.m2)
        let channel = try h.finish(m3: try await server.receive(), check: .key(device.signing.publicKey))
        let hello = try #require(try channel.open(try await server.receive()))
        #expect(String(decoding: hello, as: UTF8.self).contains(#""t":"hello""#))
        try server.send(try channel.seal(SessionTests.welcome))
        try server.send(try channel.seal(Data(#"{"t":"event"}"#.utf8)))
        let c = try await connected
        #expect(c.welcome == SessionTests.welcome)
        #expect(c.address == "127.0.0.1:\(listener.port)")
        var messages = c.session.messages.makeAsyncIterator()
        #expect(try await messages.next() == Data(#"{"t":"event"}"#.utf8))
        server.close(.closed)
        await #expect(throws: ConnectionError.disconnected) { _ = try await messages.next() }
    }

    @Test func aLargeFrameArrivingSlowlyIsNotSilence() async throws {
        let listener = try await LoopbackListener()
        async let client = TCPTransport.connect(to: listener.endpoint)
        let server = try await listener.raw()
        let device = try await client
        let hearing = HearingClock()
        device.observe(hearing)
        let start = ContinuousClock.now
        // A 200 KB frame, in pieces 100 ms apart.
        let length = 200_000
        server.send(content: Data([0, 3, 0x0d, 0x40]), completion: .idempotent)
        for _ in 0..<4 {
            try await Task.sleep(for: .milliseconds(100))
            server.send(content: Data(count: length / 4), completion: .idempotent)
        }
        let frame = try await device.receive()
        #expect(frame.count == length)
        let heard = hearing.withLock { $0 }
        #expect(heard.last - start >= .milliseconds(300), "the clock moved with the pieces")
        #expect(heard.frameStart == nil, "the frame is complete")
        server.cancel()
    }

    @Test func theLastAddressIsTriedWhenNoTagAnswers() async throws {
        let listener = try await LoopbackListener()
        async let found = LocalPath.first(
            tags: ["no-such-tag-\(UUID().uuidString.prefix(8).lowercased())"], timeout: .seconds(5),
            fallback: listener.endpoint, fallbackAfter: .milliseconds(100)
        ) { endpoint throws(ConnectionError) in try await TCPTransport.connect(to: endpoint) }
        let server = try await listener.transport()
        let device = try await found
        try device.send(Data("hi".utf8))
        #expect(try await server.receive() == Data("hi".utf8))
        device.close(.closed)
    }

    @Test func nothingFoundIsNotFound() async throws {
        await #expect(throws: ConnectionError.notFound) {
            try await LocalPath.first(tags: ["no-such-tag-xyz"], timeout: .milliseconds(300)) {
                endpoint throws(ConnectionError) in try await TCPTransport.connect(to: endpoint)
            }
        }
    }

    @Test func theWholeSearchIsBounded() async throws {
        let listener = try await LoopbackListener()
        let start = ContinuousClock.now
        // The only candidate never answers: the search ends at its limit anyway.
        await #expect(throws: ConnectionError.timeout("the Mac on the local network")) {
            try await LocalPath.first(
                tags: ["no-such-tag-xyz"], timeout: .milliseconds(200), fallback: listener.endpoint,
                fallbackAfter: .milliseconds(10), allowance: .milliseconds(300)
            ) { endpoint throws(ConnectionError) in
                let t = try await TCPTransport.connect(to: endpoint)
                return try await t.receive()
            }
        }
        #expect(ContinuousClock.now - start < .seconds(2))
    }

    @Test func endpoints() {
        #expect(NWEndpoint(hostPort: "127.0.0.1:7400") == .hostPort(host: "127.0.0.1", port: 7400))
        #expect(NWEndpoint(hostPort: "[::1]:7400") == .hostPort(host: "::1", port: 7400))
        #expect(NWEndpoint(hostPort: "mac.local:1") == .hostPort(host: "mac.local", port: 1))
        for bad in ["127.0.0.1", ":7400", "host:0", "host:x", "host:70000"] {
            #expect(NWEndpoint(hostPort: bad) == nil, "\(bad)")
        }
    }
}

@Suite struct LocalTagTests {
    @Test func tagsDependOnTheKeyAndTheDay() {
        let key = Data(repeating: 1, count: 32)
        let tag = LocalTags.discovery(key: key, day: 20_000)
        #expect(tag.count == 16 && tag == tag.lowercased())
        #expect(tag != LocalTags.discovery(key: key, day: 20_001))
        #expect(tag != LocalTags.discovery(key: Data(repeating: 2, count: 32), day: 20_000))
        #expect(LocalTags.pairing(ticket: key) != tag)
        #expect(LocalTags.day(of: Date(timeIntervalSince1970: 86_400 * 3 + 5)) == 3)
        let now = Date(timeIntervalSince1970: 86_400 * 20_000 + 10)
        #expect(LocalTags.discovery(key: key, at: now)
            == [LocalTags.discovery(key: key, day: 20_000), LocalTags.discovery(key: key, day: 19_999)])
    }

    @Test func framing() throws {
        #expect(try LocalFrame.encode(Data("abc".utf8)) == Data([0, 0, 0, 3]) + Data("abc".utf8))
        #expect(try LocalFrame.length(header: Data([0, 0, 0, 3])) == 3)
        #expect(try LocalFrame.length(header: Data([0, 8, 0, 0])) == LocalFrame.maxPayload)
        #expect(throws: RCAError.tooLarge) { try LocalFrame.encode(Data(count: LocalFrame.maxPayload + 1)) }
        #expect(throws: RCAError.tooLarge) { try LocalFrame.length(header: Data([0xff, 0xff, 0xff, 0xff])) }
        #expect(throws: RCAError.malformed("frame header")) { try LocalFrame.length(header: Data([0, 0, 3])) }
    }
}
