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
/// The stream ends by throwing a `ConnectionError` when the connection ends, or finishes
/// normally after `close()`. The session keeps its connection until one of these happens,
/// so close it when it is no longer needed.
public actor ChannelSession {
    /// Incoming application messages. One consumer.
    public nonisolated let messages: AsyncThrowingStream<Data, any Error>
    /// The six words of the handshake transcript, compared with the Mac's while pairing.
    public nonisolated let fingerprint: [String]
    /// The handshake transcript hash.
    nonisolated let th3: Data

    private let transport: any RelayTransport
    private let channel: Channel
    private let continuation: AsyncThrowingStream<Data, any Error>.Continuation
    private var ack: AckState
    private var ackTimer: Task<Void, Never>?
    /// Why the session ended, once it has.
    public private(set) var closeReason: ConnectionError?

    private init(transport: any RelayTransport, channel: Channel, ack: AckState) {
        self.transport = transport
        self.channel = channel
        self.ack = ack
        fingerprint = channel.fingerprint
        th3 = channel.th3
        (messages, continuation) = AsyncThrowingStream.makeStream(of: Data.self)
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
        let session = ChannelSession(transport: transport, channel: channel, ack: ack)
        await session.start()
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

    private func start() {
        continuation.onTermination = { [weak self] _ in
            Task { await self?.close() }
        }
        Task { await self.run() }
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

    /// Ends the session. `messages` finishes without an error.
    public func close() {
        finish(.closed)
    }

    private func run() async {
        while closeReason == nil {
            let frame: Frame
            do {
                frame = try await transport.receive()
            } catch {
                finish(error)
                return
            }
            receive(frame)
        }
    }

    private func receive(_ frame: Frame) {
        guard closeReason == nil else { return }
        guard frame.kind == Frame.kindData else {
            switch try? frame.controlMessage() {
            case .host(online: false): finish(.hostOffline)
            // Any relay error on an established channel means a frame was lost.
            case .error(let code, _, let message): finish(.relay(code: code, message: message))
            default: break
            }
            return
        }
        let plaintext: Data?
        do throws(RCAError) {
            plaintext = try channel.open(frame.payload)
        } catch {
            finish(.channel(error))
            return
        }
        // A duplicate, or an ack-only record.
        guard let plaintext, !plaintext.isEmpty else { return }
        guard String(data: plaintext, encoding: .utf8) != nil else {
            finish(.unexpected("a message that is not UTF-8"))
            return
        }
        continuation.yield(plaintext)
        switch ack.received(recordBytes: frame.payload.count) {
        case .ackNow: sendAck()
        case .startTimer:
            let delay = ack.delay
            ackTimer = Task { [weak self] in
                do { try await Task.sleep(for: delay) } catch { return }
                await self?.ackTimerFired()
            }
        case .none: break
        }
    }

    private func ackTimerFired() {
        if ack.pending, closeReason == nil { sendAck() }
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
        ackTimer?.cancel()
        ackTimer = nil
    }

    private func finish(_ reason: ConnectionError) {
        guard closeReason == nil else { return }
        closeReason = reason
        ackTimer?.cancel()
        transport.close(reason)
        if reason == .closed {
            continuation.finish()
        } else {
            continuation.finish(throwing: reason)
        }
    }
}
