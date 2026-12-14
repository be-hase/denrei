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
            device.send(payload)
            #expect(try await server.receive() == payload)
            server.send(payload)
            #expect(try await device.receive() == payload)
        }
        try await device.flush()
        server.close(.closed)
        await #expect(throws: ConnectionError.disconnected) { try await device.receive() }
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

        async let session = ChannelSession.connect(to: host, keys: device.deviceKeys, at: listener.endpoint)
        let server = try await listener.transport()
        let h = try HostHandshake.respond(hostKey: hostSigner, m1: try await server.receive())
        server.send(h.m2)
        let channel = try h.finish(m3: try await server.receive(), check: .key(device.signing.publicKey))
        let s = try await session
        try await s.send(json: Data(#"{"t":"hello"}"#.utf8))
        #expect(try channel.open(try await server.receive()) == Data(#"{"t":"hello"}"#.utf8))
        server.send(try channel.seal(Data(#"{"t":"welcome"}"#.utf8)))
        var messages = s.messages.makeAsyncIterator()
        #expect(try await messages.next() == Data(#"{"t":"welcome"}"#.utf8))
        server.close(.closed)
        await #expect(throws: ConnectionError.disconnected) { _ = try await messages.next() }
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
