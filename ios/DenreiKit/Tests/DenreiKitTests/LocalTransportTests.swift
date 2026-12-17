import CryptoKit
import Foundation
import Network
import Synchronization
import Testing

@testable import DenreiKit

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
        listener.start(queue: DispatchQueue(label: "denrei.test.listener"))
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
        nw.start(queue: DispatchQueue(label: "denrei.test.raw"))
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
            key: hostSigner.publicKey, name: "mac", boxKey: boxKey, discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1_765_600_000_000)

        async let connected = ChannelSession.connect(
            to: host, keys: device.deviceKeys, hello: Hello(app: .init(version: "test")), at: listener.endpoint)
        let server = try await listener.transport()
        let h = try HostHandshake.respond(hostKey: hostSigner, m1: try await server.receive())
        try server.send(h.m2)
        let channel = try h.finish(m3: try await server.receive(), check: .key(device.signing.publicKey))
        let hello = try #require(try channel.open(try await server.receive()))
        #expect(String(decoding: hello, as: UTF8.self).contains(#""t":"hello""#))
        try server.send(try channel.seal(SessionTests.welcome))
        try server.send(try channel.seal(Data(#"{"t":"note"}"#.utf8)))
        let c = try await connected
        #expect(c.welcome == SessionTests.welcome)
        #expect(c.address == "127.0.0.1:\(listener.port)")
        var messages = c.session.messages.makeAsyncIterator()
        #expect(try await messages.next() == Data(#"{"t":"note"}"#.utf8))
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

    /// The endpoints a search tried, in order.
    final class Tried: Sendable {
        let list = Mutex<[NWEndpoint]>([])
        func add(_ endpoint: NWEndpoint) { list.withLock { $0.append(endpoint) } }
        var all: [NWEndpoint] { list.withLock { $0 } }
    }

    static func endpoint(_ port: NWEndpoint.Port) -> NWEndpoint { .hostPort(host: "192.0.2.1", port: port) }

    @Test func theLastAddressGoesAheadOfQueuedCandidates() async throws {
        let (changes, browse) = AsyncThrowingStream.makeStream(of: LocalBrowser.Change.self)
        let stale = (1...5).map { Self.endpoint(NWEndpoint.Port(rawValue: $0)!) }
        for e in stale { browse.yield(.added(e)) }
        let last = Self.endpoint(7400)
        let tried = Tried()
        let found = try await LocalPath.first(
            changes, window: BrowseWindow(timeout: .seconds(5)), fallback: last,
            fallbackAfter: .milliseconds(100), allowance: .seconds(5)
        ) { endpoint throws(ConnectionError) -> NWEndpoint in
            tried.add(endpoint)
            guard endpoint == last else {
                try? await Task.sleep(for: .milliseconds(150))
                throw .network("gone")
            }
            return endpoint
        }
        #expect(found == last)
        #expect(tried.all == [stale[0], last], "after the candidate under way, not after the queue")
        browse.finish()
    }

    @Test func aServiceThatWentAwayIsNotTried() async throws {
        let (changes, browse) = AsyncThrowingStream.makeStream(of: LocalBrowser.Change.self)
        let (a, b, c) = (Self.endpoint(1), Self.endpoint(2), Self.endpoint(3))
        let tried = Tried()
        let search = Task { () async throws(ConnectionError) -> NWEndpoint in
            try await LocalPath.first(
                changes, window: BrowseWindow(timeout: .seconds(5)), fallback: nil,
                fallbackAfter: .seconds(2), allowance: .seconds(5)
            ) { endpoint throws(ConnectionError) -> NWEndpoint in
                tried.add(endpoint)
                if endpoint == a {
                    // While this one is tried, b comes and goes, and c comes.
                    browse.yield(.added(b))
                    browse.yield(.removed(b))
                    browse.yield(.added(c))
                    try? await Task.sleep(for: .milliseconds(100))
                    throw .network("refused")
                }
                return endpoint
            }
        }
        browse.yield(.added(a))
        #expect(try await search.value == c)
        #expect(tried.all == [a, c])
        browse.finish()
    }

    @Test func theBrowseWindowWaitsForThePermissionPrompt() {
        let window = BrowseWindow(timeout: .seconds(10), permissionWait: .seconds(60))
        let first = window.current.ends
        window.access(denied: false)
        #expect(window.current.ends == first, "ready from the start: unchanged")
        window.access(denied: true)
        #expect(window.current.denied && window.current.ends - first == .seconds(60))
        window.access(denied: false)
        let ends = window.current.ends
        #expect(!window.current.denied)
        #expect(ends - ContinuousClock.now > .seconds(9), "counted from the grant")
        #expect(ends - ContinuousClock.now <= .seconds(10))
    }

    @Test func theSearchWaitsWhileAccessIsPending() async throws {
        let (changes, browse) = AsyncThrowingStream.makeStream(of: LocalBrowser.Change.self)
        let window = BrowseWindow(timeout: .milliseconds(100), permissionWait: .seconds(5))
        window.access(denied: true)
        let mac = Self.endpoint(7400)
        let search = Task { () async throws(ConnectionError) -> NWEndpoint in
            try await LocalPath.first(
                changes, window: window, fallback: nil, fallbackAfter: .seconds(2), allowance: .milliseconds(100)
            ) { endpoint throws(ConnectionError) -> NWEndpoint in endpoint }
        }
        // Well past the browse timeout and the allowance: the user answers the prompt.
        try await Task.sleep(for: .milliseconds(600))
        window.access(denied: false)
        browse.yield(.added(mac))
        #expect(try await search.value == mac)
        browse.finish()
    }

    @Test func theLastAddressIsTriedAgainOnceAccessIsGranted() async throws {
        let (changes, browse) = AsyncThrowingStream.makeStream(of: LocalBrowser.Change.self)
        // Limits far beyond what the test takes, so a slow run doesn't reach them.
        let window = BrowseWindow(timeout: .milliseconds(100), permissionWait: .seconds(60))
        window.access(denied: true)
        let last = Self.endpoint(7400)
        let tried = Tried()
        let search = Task { () async throws(ConnectionError) -> NWEndpoint in
            try await LocalPath.first(
                changes, window: window, fallback: last, fallbackAfter: .milliseconds(10), allowance: .seconds(30)
            ) { endpoint throws(ConnectionError) -> NWEndpoint in
                tried.add(endpoint)
                if window.current.denied { throw .network("local network access is off") }
                return endpoint
            }
        }
        // Tried once, and not again while the prompt is up, however late the tasks run.
        let deadline = ContinuousClock.now + .seconds(30)
        while tried.all.isEmpty, ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(10)) }
        try await Task.sleep(for: .milliseconds(300))
        #expect(tried.all == [last], "tried once while the prompt is up")
        window.access(denied: false)
        #expect(try await search.value == last)
        #expect(tried.all == [last, last])
        browse.finish()
    }

    @Test func accessGrantedDuringTheLastAddressTryStillRetriesIt() async throws {
        let (changes, browse) = AsyncThrowingStream.makeStream(of: LocalBrowser.Change.self)
        let window = BrowseWindow(timeout: .milliseconds(100), permissionWait: .seconds(5))
        window.access(denied: true)
        let last = Self.endpoint(7400)
        let tried = Tried()
        let found = try await LocalPath.first(
            changes, window: window, fallback: last, fallbackAfter: .milliseconds(10), allowance: .seconds(1)
        ) { endpoint throws(ConnectionError) -> NWEndpoint in
            tried.add(endpoint)
            guard tried.all.count > 1 else {
                // Allowed while this try is still failing.
                window.access(denied: false)
                throw .network("local network access is off")
            }
            return endpoint
        }
        #expect(found == last && tried.all == [last, last])
        browse.finish()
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
        #expect(throws: DenreiError.tooLarge) { try LocalFrame.encode(Data(count: LocalFrame.maxPayload + 1)) }
        #expect(throws: DenreiError.tooLarge) { try LocalFrame.length(header: Data([0xff, 0xff, 0xff, 0xff])) }
        #expect(throws: DenreiError.malformed("frame header")) { try LocalFrame.length(header: Data([0, 0, 3])) }
    }
}
