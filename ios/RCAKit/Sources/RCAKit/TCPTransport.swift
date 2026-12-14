import Foundation
import Network
import Synchronization

/// The local path's TCP connection on Network.framework, framed as `u32 length || payload`
/// (docs/spec/04-transport.md#local-path).
///
/// Received frames wait in a bounded queue: while it is full, nothing more is read from the
/// socket. Frames to send are queued too; a connection that doesn't take them fast enough
/// is ended. Dropping the transport closes the connection. The keepalive and the silence
/// limit belong to the channel on top (`ChannelSession`), since a keepalive is a record.
public final class TCPTransport: FrameTransport {
    /// Time to set up the TCP connection.
    public static let connectTimeout: Duration = .seconds(5)
    /// Received frames waiting to be read.
    static let receiveQueue = (count: 64, bytes: 2 * 1024 * 1024)
    /// Frames waiting to be written before the connection is given up.
    static let sendQueue = (count: 1024, bytes: 8 * 1024 * 1024)

    private let connection: Connection

    /// Wraps a connection that hasn't been started (a test's accepted connection, say) and
    /// starts it.
    init(_ nw: NWConnection) {
        connection = Connection(nw)
    }

    deinit {
        connection.close(.closed)
    }

    /// Connects to `endpoint`: a Bonjour service from `LocalBrowser`, or a host and port.
    public static func connect(
        to endpoint: NWEndpoint, timeout: Duration = connectTimeout
    ) async throws(ConnectionError) -> TCPTransport {
        let tcp = NWProtocolTCP.Options()
        tcp.noDelay = true
        tcp.connectionTimeout = max(1, Int(timeout.components.seconds))
        let transport = TCPTransport(NWConnection(to: endpoint, using: NWParameters(tls: nil, tcp: tcp)))
        do throws(ConnectionError) {
            try await withDeadline(transport, timeout, "the connection to the Mac") { () async throws(ConnectionError) in
                try await transport.connection.ready.next()
            }
            try transport.checkCancellation()
        } catch {
            transport.close(error)
            throw error
        }
        return transport
    }

    public func send(_ payload: Data) { connection.send(payload) }
    public func flush() async throws(ConnectionError) { try await connection.outbox.flush() }
    public func close(_ reason: ConnectionError) { connection.close(reason) }

    public func receive() async throws(ConnectionError) -> Data {
        do {
            return try await connection.inbox.next()
        } catch {
            if Task.isCancelled { close(.closed) }
            throw error
        }
    }

    /// The socket and its reader. Separate from `TCPTransport`, which the reader doesn't
    /// hold, so that dropping the transport closes the connection.
    private final class Connection: @unchecked Sendable {
        // `NWConnection` is thread-safe; it's only not marked `Sendable`.
        let inbox = Inbox<Data>(
            maxCount: TCPTransport.receiveQueue.count, maxBytes: TCPTransport.receiveQueue.bytes, size: \.count)
        let outbox = WriteQueue(maxCount: TCPTransport.sendQueue.count, maxBytes: TCPTransport.sendQueue.bytes)
        /// Gets one item when the connection is ready, or ends with the reason it failed.
        let ready = Inbox<Void>()
        private let nw: NWConnection
        private let reader = Mutex<Task<Void, Never>?>(nil)

        init(_ nw: NWConnection) {
            self.nw = nw
            nw.stateUpdateHandler = { [weak self] state in
                guard let self else { return }
                switch state {
                case .ready:
                    startReading()
                    ready.append(())
                case .waiting(let error):
                    // No route to the peer now. On the local path that means trying another
                    // candidate (or later), not waiting for the network to change.
                    close(.network(error.localizedDescription))
                case .failed(let error):
                    close(.network(error.localizedDescription))
                default:
                    break
                }
            }
            nw.start(queue: DispatchQueue(label: "rca.tcp"))
        }

        private func startReading() {
            let task = Task { [self] in
                do throws(ConnectionError) {
                    while true {
                        let header = try await read(LocalFrame.headerLength)
                        let length: Int
                        do throws(RCAError) { length = try LocalFrame.length(header: header) } catch {
                            throw .channel(error)
                        }
                        let payload = length == 0 ? Data() : try await read(length)
                        guard await inbox.push(payload) else { return }
                    }
                } catch {
                    close(error)
                }
            }
            reader.withLock { $0 = task }
            // Closed while starting, before `close` could see the reader.
            if inbox.ended != nil { task.cancel() }
        }

        /// Exactly `count` bytes. The connection's end before them is `.disconnected`.
        private func read(_ count: Int) async throws(ConnectionError) -> Data {
            let result = await withCheckedContinuation { (c: CheckedContinuation<Result<Data, ConnectionError>, Never>) in
                nw.receive(minimumIncompleteLength: count, maximumLength: count) { data, _, isComplete, error in
                    if let data, data.count == count {
                        c.resume(returning: .success(data))
                    } else if let error {
                        c.resume(returning: .failure(.network(error.localizedDescription)))
                    } else if isComplete {
                        c.resume(returning: .failure(.disconnected))
                    } else {
                        c.resume(returning: .failure(.network("a short read")))
                    }
                }
            }
            return try result.get()
        }

        func send(_ payload: Data) {
            guard inbox.ended == nil else { return }
            let frame: Data
            do throws(RCAError) { frame = try LocalFrame.encode(payload) } catch {
                close(.channel(error))
                return
            }
            let fits = outbox.enqueue(bytes: frame.count) {
                nw.send(content: frame, completion: .contentProcessed { [weak self] error in
                    guard let self else { return }
                    if let error {
                        close(.network(error.localizedDescription))
                    } else {
                        outbox.written(bytes: frame.count)
                    }
                })
            }
            if !fits { close(.network("the connection does not take frames fast enough")) }
        }

        func close(_ reason: ConnectionError) {
            guard inbox.finish(reason) else { return }
            ready.finish(reason)
            reader.withLock { $0 }?.cancel()
            outbox.finish(reason)
            nw.cancel()
        }
    }
}

extension NWEndpoint {
    /// A `host:port` address, such as `127.0.0.1:7400`, `mac.local:7400` or `[::1]:7400`.
    public init?(hostPort text: String) {
        guard let colon = text.lastIndex(of: ":"), let port = NWEndpoint.Port(String(text[text.index(after: colon)...]))
        else { return nil }
        var host = String(text[..<colon])
        if host.hasPrefix("["), host.hasSuffix("]") { host = String(host.dropFirst().dropLast()) }
        guard !host.isEmpty, port.rawValue != 0 else { return nil }
        self = .hostPort(host: NWEndpoint.Host(host), port: port)
    }
}
