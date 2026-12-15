import CryptoKit
import Foundation
import Network

/// When to acknowledge received records (docs/spec/05-protocol.md#records): every record
/// carries an ack, and a side with nothing to send sends an ack-only record (empty
/// plaintext) 1 s after receiving records, or at once when 32 records or 1 MiB are
/// unacknowledged.
struct AckState {
    enum Action: Equatable {
        /// Send an ack-only record now.
        case ackNow
        /// Send one after `delay` unless something else is sent first.
        case startTimer
        /// A timer is already running.
        case none
    }

    var maxRecords = 32
    var maxBytes = 1024 * 1024
    var delay: Duration = .seconds(1)

    private(set) var records = 0
    private(set) var bytes = 0

    /// A record with an application message arrived (ack-only records don't count).
    mutating func received(recordBytes: Int) -> Action {
        records += 1
        bytes += recordBytes
        if records >= maxRecords || bytes >= maxBytes { return .ackNow }
        return records == 1 ? .startTimer : .none
    }

    /// A record went out: it carried the ack.
    mutating func sent() {
        records = 0
        bytes = 0
    }

    var pending: Bool { records > 0 }
}

/// The channel's timers (docs/spec/04-transport.md#limits).
struct ChannelTimers: Sendable {
    /// Time from sending M1 to the daemon's answer.
    var handshake: Duration = .seconds(5)
    /// An empty record goes out when nothing was sent for this long.
    var keepalive: Duration = .seconds(20)
    /// The connection is closed when nothing was heard for this long.
    var silence: Duration = .seconds(45)
    /// Time from sending `hello` to the daemon's `welcome`.
    var welcome: Duration = .seconds(10)
}

/// An encrypted channel to the daemon: the handshake, then application messages in
/// records, acknowledged by the spec's rules and kept alive with empty records.
///
/// Incoming messages arrive on `messages`, one UTF-8 JSON object each (see `ServerMessage`).
/// The sequence ends by throwing a `ConnectionError` when the connection ends, or finishes
/// normally after `close()`. Received messages wait in a bounded queue: while it is full,
/// nothing more is read from the connection. Dropping the session closes it.
public actor ChannelSession {
    /// Messages received and not yet read.
    static let messageQueue = (count: 256, bytes: 4 * 1024 * 1024)

    /// The six words of the handshake transcript, compared with the Mac's while pairing.
    public nonisolated let fingerprint: [String]
    /// The handshake transcript hash.
    nonisolated let th3: Data

    private nonisolated let transport: any FrameTransport
    private nonisolated let inbox = Inbox<Data>(
        maxCount: ChannelSession.messageQueue.count, maxBytes: ChannelSession.messageQueue.bytes, size: \.count)
    /// Gets one item when the first record after the handshake has opened: the daemon's first
    /// authenticated record on this channel.
    private nonisolated let firstRecord = Inbox<Void>()
    private var heardRecord = false
    /// When the daemon was last heard from; updated by the reading loop.
    private nonisolated let hearing = HearingClock()
    private nonisolated let timers: ChannelTimers
    private let channel: Channel
    private var ack: AckState
    private var ackTimer: Task<Void, Never>?
    /// Tells a timer that has already fired from the current one.
    private var ackGeneration = 0
    /// When the last record went out, for the keepalive.
    private var lastSent = ContinuousClock.now
    private var liveness: Task<Void, Never>?
    /// Why the session ended, once it has.
    public private(set) var closeReason: ConnectionError?

    private init(transport: any FrameTransport, channel: Channel, ack: AckState, timers: ChannelTimers) {
        self.transport = transport
        self.channel = channel
        self.ack = ack
        self.timers = timers
        fingerprint = channel.fingerprint
        th3 = channel.th3
    }

    deinit {
        inbox.finish(.closed)
        transport.close(.closed)
        ackTimer?.cancel()
        liveness?.cancel()
    }

    /// Incoming application messages. One reader at a time; iterating keeps the session alive.
    public nonisolated var messages: Messages { Messages(session: self) }

    public struct Messages: AsyncSequence, Sendable {
        public typealias Element = Data
        public typealias Failure = ConnectionError
        let session: ChannelSession

        public func makeAsyncIterator() -> AsyncIterator { AsyncIterator(session: session) }

        /// Ends after `close()` or when the connection ends (by throwing its reason); after
        /// that it returns `nil`. Cancelling the task that waits for a message closes the
        /// session, and the iterator then returns `nil`.
        public struct AsyncIterator: AsyncIteratorProtocol {
            /// Held so that iterating keeps the session alive.
            let session: ChannelSession
            private var finished = false

            init(session: ChannelSession) {
                self.session = session
            }

            public mutating func next() async throws(ConnectionError) -> Data? {
                try await next(isolation: nil)
            }

            public mutating func next(isolation actor: isolated (any Actor)?) async throws(ConnectionError) -> Data? {
                guard !finished else { return nil }
                do {
                    if let message = try await Self.read(session) { return message }
                    finished = true
                    return nil
                } catch {
                    finished = true
                    throw error
                }
            }

            private static func read(_ session: ChannelSession) async throws(ConnectionError) -> Data? {
                do {
                    return try await session.inbox.next()
                } catch .closed {
                    // Closed here, or the reading task was cancelled: either way the
                    // session is done.
                    await session.close()
                    return nil
                }
            }
        }
    }

    /// Runs the handshake over a new connection and starts reading. The whole handshake,
    /// up to M3 being written, has one deadline. A cancelled task stops before M1 and before
    /// M3, so a pairing given up after M2 doesn't use up the ticket. `sendingM3` runs just
    /// before the last cancellation check, so whoever cancels and then finds it hasn't run
    /// knows M3 never left.
    static func open(
        over transport: any FrameTransport, mode: HandshakeMode, hostKey: P256.Signing.PublicKey,
        deviceID: KeyID, auth: DeviceAuth, ack: AckState = AckState(), timers: ChannelTimers = ChannelTimers(),
        sendingM3: (@Sendable () -> Void)? = nil
    ) async throws(ConnectionError) -> ChannelSession {
        do throws(ConnectionError) {
            let channel = try await withDeadline(transport, timers.handshake, "the daemon's handshake") {
                () async throws(ConnectionError) -> Channel in
                try transport.checkCancellation()
                let handshake = DeviceHandshake.start(mode: mode, hostKey: hostKey, deviceID: deviceID)
                try transport.send(handshake.m1)
                let m2 = try await transport.receive()
                let m3: Data
                let channel: Channel
                do throws(RCAError) {
                    (m3, channel) = try handshake.finish(m2: m2, auth: auth)
                } catch {
                    throw .channel(error)
                }
                // Checked and sent in one synchronous step: nothing can run in between, so a
                // pairing cancelled before this point sends no M3. (One cancelled after it
                // has already handed M3 to the network.)
                sendingM3?()
                try transport.checkCancellation()
                try transport.send(m3)
                // A connection that failed meanwhile shows here, not after this candidate won.
                try await transport.flush()
                return channel
            }
            let session = ChannelSession(transport: transport, channel: channel, ack: ack, timers: timers)
            await session.begin()
            return session
        } catch {
            transport.close(error)
            throw error
        }
    }

    /// How long to look for the Mac on the local network.
    public static let browseTimeout: Duration = .seconds(10)

    /// A channel to a paired host, opened up to its `welcome`.
    public struct Connected: Sendable {
        public let session: ChannelSession
        /// The daemon's `welcome` (UTF-8 JSON), the first message. `session.messages` goes on
        /// after it.
        public let welcome: Data
        /// Where the host was reached on the local network (`ip:port`), to keep as
        /// `PairedHost.lastAddress`. `nil` over the internet path.
        public let address: String?
        /// The path the channel runs on.
        public let path: ChannelPath
    }

    /// Connects to a paired host as this device: looks for the host's discovery tags on the
    /// local network (and tries its last address when none answers), runs the device
    /// handshake, sends `hello` and waits for `welcome`. A candidate counts only once its
    /// authenticated `welcome` has arrived; until then the next one is tried.
    public static func connect(
        to host: PairedHost, keys: DeviceKeys, hello: Hello, browsing timeout: Duration = browseTimeout
    ) async throws(ConnectionError) -> Connected {
        let fallback = host.lastAddress.flatMap { NWEndpoint(hostPort: $0) }
        guard host.discoveryKey != nil || fallback != nil else {
            throw .unexpected("this Mac can't be found on the local network until it is paired again")
        }
        return try await LocalPath.first(tags: Set(host.discoveryTags), timeout: timeout, fallback: fallback) {
            endpoint throws(ConnectionError) in try await connect(to: host, keys: keys, hello: hello, at: endpoint)
        }
    }

    /// Connects to a paired host at a known address, such as `127.0.0.1:port` during
    /// development.
    public static func connect(
        to host: PairedHost, keys: DeviceKeys, hello: Hello, at endpoint: NWEndpoint
    ) async throws(ConnectionError) -> Connected {
        let transport = try await TCPTransport.connect(to: endpoint)
        return try await connect(to: host, keys: keys, hello: hello, over: transport)
    }

    static func connect(
        to host: PairedHost, keys: DeviceKeys, hello: Hello, over transport: any FrameTransport,
        path: ChannelPath = .local, timers: ChannelTimers = ChannelTimers()
    ) async throws(ConnectionError) -> Connected {
        let opened = try await handshake(to: host, keys: keys, over: transport, path: path, timers: timers)
        return try await welcome(opened, hello: hello)
    }

    /// A channel whose device handshake has finished, before `hello`.
    struct Opened: Sendable {
        let session: ChannelSession
        let address: String?
        let path: ChannelPath
    }

    /// Runs the device handshake over `transport`. In device mode its end decides which path
    /// wins (docs/spec/04-transport.md#signaling, "The winner").
    static func handshake(
        to host: PairedHost, keys: DeviceKeys, over transport: any FrameTransport, path: ChannelPath,
        timers: ChannelTimers = ChannelTimers()
    ) async throws(ConnectionError) -> Opened {
        let session = try await open(
            over: transport, mode: .device, hostKey: host.key, deviceID: keys.id, auth: .key(keys.signer),
            timers: timers)
        return Opened(session: session, address: path == .local ? transport.remoteAddress : nil, path: path)
    }

    /// Sends `hello` on a channel that won, and waits for `welcome`.
    static func welcome(_ opened: Opened, hello: Hello) async throws(ConnectionError) -> Connected {
        let session = opened.session
        let transport = session.transport
        // The clock as it is sent, not when connecting began (a search, a handshake and an
        // internet attempt come before): the daemon reads the device's offset from it.
        var hello = hello
        hello.clock = Date.now.unixMilliseconds
        do throws(ConnectionError) {
            try await session.send(hello)
            let welcome = try await withDeadline(transport, session.timers.welcome, "the daemon's welcome") {
                () async throws(ConnectionError) -> Data in try await session.inbox.next()
            }
            guard case .welcome? = try? ServerMessage(json: welcome) else {
                throw .unexpected("expected welcome from the daemon")
            }
            try transport.checkCancellation()
            return Connected(session: session, welcome: welcome, address: opened.address, path: opened.path)
        } catch {
            await session.end(error)
            throw error
        }
    }

    /// The peer's address (`ip:port`), if the path has one.
    public nonisolated var remoteAddress: String? { transport.remoteAddress }

    private func begin() {
        transport.observe(hearing)
        startReading()
        // The keepalive and the silence limit. Holds the session only while it checks.
        liveness = Task { [weak self, hearing, timers] in
            while true {
                guard let due = await self?.keepaliveDue() else { return }
                let silentAt = hearing.withLock { $0.silentAt(limit: timers.silence) }
                do { try await Task.sleep(until: min(due, silentAt ?? due)) } catch { return }
                guard await self?.checkLiveness() == true else { return }
            }
        }
    }

    /// When an empty record is due, or `nil` once the session has ended.
    private func keepaliveDue() -> ContinuousClock.Instant? {
        closeReason == nil ? lastSent + timers.keepalive : nil
    }

    /// Ends a silent connection, or keeps a quiet one alive. False once the session has ended.
    private func checkLiveness() -> Bool {
        guard closeReason == nil else { return false }
        let now = ContinuousClock.now
        if hearing.withLock({ $0.isSilent(now: now, limit: timers.silence) }) {
            finish(.timeout("the Mac (nothing heard for \(timers.silence.components.seconds) s)"))
            return false
        }
        if now >= lastSent + timers.keepalive { sendAck() }
        return closeReason == nil
    }

    /// Reads frames until the connection ends. The loop holds the session only while it
    /// handles a frame, so a session nobody holds goes away (and its deinit closes it).
    private nonisolated func startReading() {
        Task { [weak self, transport, inbox, hearing] in
            while true {
                let frame: Data
                do throws(ConnectionError) {
                    frame = try await transport.receive()
                } catch {
                    await self?.finish(error)
                    return
                }
                hearing.withLock { $0.last = .now }
                guard let step = await self?.accept(frame) else { return }
                switch step {
                case .deliver(let message):
                    // Waits while the reader is behind. Nothing is read meanwhile, so that
                    // time doesn't count as silence.
                    hearing.withLock { $0.blocked = true }
                    let open = await inbox.push(message)
                    hearing.withLock {
                        $0.blocked = false
                        $0.last = .now
                    }
                    guard open else { return }
                case .skip: continue
                case .end: return
                }
            }
        }
    }

    private enum Step: Sendable {
        case deliver(Data)
        case skip
        case end
    }

    /// Sends one application message (UTF-8 JSON, at most 256 KiB).
    public func send(json: Data) throws(ConnectionError) {
        if let closeReason { throw closeReason }
        let record: Data
        do throws(RCAError) {
            record = try channel.seal(json)
        } catch .tooLarge {
            throw .channel(.tooLarge)  // nothing was sealed: the channel goes on
        } catch {
            finish(.channel(error))
            throw .channel(error)
        }
        // The record is sealed: if the connection doesn't take it, the channel can't go on.
        do throws(ConnectionError) { try transport.send(record) } catch {
            finish(error)
            throw error
        }
        recordSent()
    }

    /// Sends one application message, such as `Hello` or `Command`.
    public func send(_ message: some Encodable & Sendable) throws(ConnectionError) {
        let json: Data
        do { json = try JSONEncoder().encode(message) } catch { throw .unexpected("cannot encode \(type(of: message))") }
        try send(json: json)
    }

    /// Waits until everything sent so far has been written to the connection, for example
    /// before closing.
    public func flush() async throws(ConnectionError) {
        if let closeReason { throw closeReason }
        try await transport.flush()
    }

    /// Ends the session. `messages` finishes without an error.
    public func close() {
        finish(.closed)
    }

    func end(_ reason: ConnectionError) {
        finish(reason)
    }

    private func accept(_ frame: Data) -> Step {
        guard closeReason == nil else { return .end }
        let plaintext: Data?
        do throws(RCAError) {
            plaintext = try channel.open(frame)
        } catch {
            finish(.channel(error))
            return .end
        }
        if !heardRecord {
            heardRecord = true
            firstRecord.append(())
        }
        // A duplicate, or an ack-only record.
        guard let plaintext, !plaintext.isEmpty else { return .skip }
        guard String(data: plaintext, encoding: .utf8) != nil else {
            finish(.unexpected("a message that is not UTF-8"))
            return .end
        }
        switch ack.received(recordBytes: frame.count) {
        case .ackNow: sendAck()
        case .startTimer:
            let (delay, generation) = (ack.delay, ackGeneration)
            ackTimer = Task { [weak self] in
                do { try await Task.sleep(for: delay) } catch { return }
                await self?.ackTimerFired(generation)
            }
        case .none: break
        }
        return .deliver(plaintext)
    }

    func ackTimerFired(_ generation: Int) {
        // A timer that woke after a send already carried its ack belongs to an older batch.
        if generation == ackGeneration, ack.pending, closeReason == nil { sendAck() }
    }

    private func sendAck() {
        let record: Data
        do throws(RCAError) { record = try channel.seal(Data()) } catch {
            finish(.channel(error))
            return
        }
        do throws(ConnectionError) { try transport.send(record) } catch {
            finish(error)
            return
        }
        recordSent()
    }

    /// A record went out: it carried the ack, and keeps the connection alive.
    private func recordSent() {
        lastSent = .now
        ack.sent()
        ackGeneration += 1
        ackTimer?.cancel()
        ackTimer = nil
    }

    private func finish(_ reason: ConnectionError) {
        guard closeReason == nil else { return }
        closeReason = reason
        ackTimer?.cancel()
        liveness?.cancel()
        transport.close(reason)
        inbox.finish(reason)
        firstRecord.finish(reason)
    }

    /// Waits for the daemon's first authenticated record on this channel (an acknowledgement
    /// counts). During pairing, it shows that this channel's handshake won the ticket. Throws
    /// the reason the session ended, if it ends first. One waiter at a time.
    nonisolated func heardFromDaemon() async throws(ConnectionError) {
        try await firstRecord.next()
    }
}
