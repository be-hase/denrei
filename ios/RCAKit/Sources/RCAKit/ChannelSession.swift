import CryptoKit
import Foundation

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

/// An encrypted channel to the daemon over the relay: the handshake, then application
/// messages in records, acknowledged by the spec's rules.
///
/// Incoming messages arrive on `messages`, one UTF-8 JSON object each (see `ServerMessage`).
/// The sequence ends by throwing a `ConnectionError` when the connection ends, or finishes
/// normally after `close()`. Received messages wait in a bounded queue: while it is full,
/// nothing more is read from the relay. Dropping the session closes it.
public actor ChannelSession {
    /// Messages received and not yet read.
    static let messageQueue = (count: 256, bytes: 4 * 1024 * 1024)

    /// The six words of the handshake transcript, compared with the Mac's while pairing.
    public nonisolated let fingerprint: [String]
    /// The handshake transcript hash.
    nonisolated let th3: Data

    private nonisolated let transport: any RelayTransport
    private nonisolated let inbox = Inbox<Data>(
        maxCount: ChannelSession.messageQueue.count, maxBytes: ChannelSession.messageQueue.bytes, size: \.count)
    private let channel: Channel
    private var ack: AckState
    private var ackTimer: Task<Void, Never>?
    /// Tells a timer that has already fired from the current one.
    private var ackGeneration = 0
    /// Why the session ended, once it has.
    public private(set) var closeReason: ConnectionError?

    private init(transport: any RelayTransport, channel: Channel, ack: AckState) {
        self.transport = transport
        self.channel = channel
        self.ack = ack
        fingerprint = channel.fingerprint
        th3 = channel.th3
    }

    deinit {
        inbox.finish(.closed)
        transport.close(.closed)
        ackTimer?.cancel()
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

    /// Runs the handshake over an authenticated relay connection and starts reading.
    static func open(
        over transport: any RelayTransport, mode: HandshakeMode, hostKey: P256.Signing.PublicKey,
        deviceID: KeyID, auth: DeviceAuth, ack: AckState = AckState()
    ) async throws(ConnectionError) -> ChannelSession {
        let handshake = DeviceHandshake.start(mode: mode, hostKey: hostKey, deviceID: deviceID)
        transport.send(.data(handshake.m1))
        let m2 = try await withDeadline(transport, .seconds(30), "the daemon's handshake") {
            () async throws(ConnectionError) -> Data in try await transport.nextData()
        }
        let m3: Data
        let channel: Channel
        do throws(RCAError) {
            (m3, channel) = try handshake.finish(m2: m2, auth: auth)
        } catch {
            transport.close(.channel(error))
            throw .channel(error)
        }
        transport.send(.data(m3))
        try transport.checkCancellation()
        let session = ChannelSession(transport: transport, channel: channel, ack: ack)
        session.startReading()
        return session
    }

    /// Connects to a paired host as this device: authenticates to the relay with the
    /// device key, then runs the device handshake. Send `Hello` first.
    public static func connect(to host: PairedHost, keys: DeviceKeys) async throws(ConnectionError) -> ChannelSession {
        let url = try RelayEndpoint.url(host.relay, path: "/v1/hosts/\(host.id)/devices/\(keys.id)/connect")
        return try await connect(to: host, keys: keys, over: WebSocketTransport(url: url))
    }

    static func connect(
        to host: PairedHost, keys: DeviceKeys, over transport: any RelayTransport
    ) async throws(ConnectionError) -> ChannelSession {
        do throws(ConnectionError) {
            try await withDeadline(transport, .seconds(15), "the relay") { () async throws(ConnectionError) in
                guard case .challenge(let c) = try await transport.nextControl() else {
                    throw .unexpected("expected a challenge from the relay")
                }
                let challenge: Data
                do throws(RCAError) { challenge = try Base64URL.decode(c) } catch { throw .channel(error) }
                let message = RelayAuth.message(hostID: host.id, clientID: keys.id, challenge: challenge)
                let sig: Data
                do throws(RCAError) { sig = try keys.signer.signature(over: message) } catch { throw .channel(error) }
                transport.send(Control.auth(key: nil, sig: Base64URL.encode(sig)))
                try await transport.awaitReady()
            }
            return try await open(
                over: transport, mode: .device, hostKey: host.key, deviceID: keys.id, auth: .key(keys.signer))
        } catch {
            transport.close(error)
            throw error
        }
    }

    /// Reads frames until the connection ends. The loop holds the session only while it
    /// handles a frame, so a session nobody holds goes away (and its deinit closes it).
    private nonisolated func startReading() {
        Task { [weak self, transport, inbox] in
            while true {
                let frame: Frame
                do throws(ConnectionError) {
                    frame = try await transport.receive()
                } catch {
                    await self?.finish(error)
                    return
                }
                guard let step = await self?.accept(frame) else { return }
                switch step {
                case .deliver(let message):
                    // Waits while the reader is behind.
                    guard await inbox.push(message) else { return }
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
        transport.send(.data(record))
        acknowledged()
    }

    /// Sends one application message, such as `Hello` or `Command`.
    public func send(_ message: some Encodable & Sendable) throws(ConnectionError) {
        let json: Data
        do { json = try JSONEncoder().encode(message) } catch { throw .unexpected("cannot encode \(type(of: message))") }
        try send(json: json)
    }

    /// Waits until everything sent so far has been written to the relay connection, for
    /// example before closing.
    public func flush() async throws(ConnectionError) {
        if let closeReason { throw closeReason }
        try await transport.flush()
    }

    /// Ends the session. `messages` finishes without an error.
    public func close() {
        finish(.closed)
    }

    private func accept(_ frame: Frame) -> Step {
        guard closeReason == nil else { return .end }
        guard frame.kind == Frame.kindData else {
            switch try? frame.controlMessage() {
            case .host(online: false):
                finish(.hostOffline)
                return .end
            case .error(let code, _, let message):
                // Any relay error on an established channel means a frame was lost.
                finish(.relay(code: code, message: message))
                return .end
            default:
                return .skip
            }
        }
        let plaintext: Data?
        do throws(RCAError) {
            plaintext = try channel.open(frame.payload)
        } catch {
            finish(.channel(error))
            return .end
        }
        // A duplicate, or an ack-only record.
        guard let plaintext, !plaintext.isEmpty else { return .skip }
        guard String(data: plaintext, encoding: .utf8) != nil else {
            finish(.unexpected("a message that is not UTF-8"))
            return .end
        }
        switch ack.received(recordBytes: frame.payload.count) {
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
        do throws(RCAError) {
            transport.send(.data(try channel.seal(Data())))
            acknowledged()
        } catch {
            finish(.channel(error))
        }
    }

    private func acknowledged() {
        ack.sent()
        ackGeneration += 1
        ackTimer?.cancel()
        ackTimer = nil
    }

    private func finish(_ reason: ConnectionError) {
        guard closeReason == nil else { return }
        closeReason = reason
        ackTimer?.cancel()
        transport.close(reason)
        inbox.finish(reason)
    }
}
