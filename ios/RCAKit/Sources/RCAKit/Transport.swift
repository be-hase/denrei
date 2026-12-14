import Foundation
import Synchronization

/// A connection to the relay that carries frames (docs/spec/04-transport.md#relay).
public protocol RelayTransport: Sendable {
    /// Queues a frame. Frames are written in the order they are queued; after the connection
    /// ends they are dropped, and `receive` reports why it ended.
    func send(_ frame: Frame)
    /// Waits until every frame queued so far has been written.
    func flush() async throws(ConnectionError)
    /// The next frame. Frames that arrived before the connection ended are returned first,
    /// then the reason it ended. One reader at a time. Cancelling the waiting task closes
    /// the connection.
    func receive() async throws(ConnectionError) -> Frame
    /// Ends the connection. The first reason given is the one `receive` reports.
    func close(_ reason: ConnectionError)
}

/// The relay's WebSocket over `URLSessionWebSocketTask`, with the keepalive of
/// docs/spec/04-transport.md: a text `ping` every 30 s, and 75 s without hearing anything
/// from the relay ends the connection.
///
/// Received frames wait in a bounded queue: while it is full, nothing more is read from the
/// socket. Frames to send are queued too; a connection that doesn't take them fast enough
/// is ended. Dropping the transport closes the connection.
public final class WebSocketTransport: RelayTransport {
    public static let pingInterval: Duration = .seconds(30)
    public static let silenceLimit: Duration = .seconds(75)
    /// Received frames waiting to be read.
    static let receiveQueue = (count: 64, bytes: 2 * 1024 * 1024)
    /// Frames waiting to be written before the connection is given up.
    static let sendQueue = (count: 1024, bytes: 8 * 1024 * 1024)

    private let connection: Connection

    public init(url: URL) {
        connection = Connection(url: url)
    }

    deinit {
        connection.close(.closed)
    }

    public func send(_ frame: Frame) { connection.send(.data(frame.encode())) }
    public func flush() async throws(ConnectionError) { try await connection.flush() }
    public func close(_ reason: ConnectionError) { connection.close(reason) }

    public func receive() async throws(ConnectionError) -> Frame {
        do {
            return try await connection.inbox.next()
        } catch {
            if Task.isCancelled { close(.closed) }
            throw error
        }
    }

    /// The socket and its loops. Separate from `WebSocketTransport`, which the loops don't
    /// hold, so that dropping the transport closes the connection.
    private final class Connection: Sendable {
        let inbox = Inbox<Frame>(
            maxCount: WebSocketTransport.receiveQueue.count, maxBytes: WebSocketTransport.receiveQueue.bytes,
            size: { $0.payload.count })
        private let session: URLSession
        private let task: URLSessionWebSocketTask
        private let writes: AsyncStream<URLSessionWebSocketTask.Message>.Continuation
        private let outbox = WriteQueue(
            maxCount: WebSocketTransport.sendQueue.count, maxBytes: WebSocketTransport.sendQueue.bytes)
        private let hearing = Mutex(Hearing(last: .now))
        private let loops = Mutex<[Task<Void, Never>]>([])

        init(url: URL) {
            session = URLSession(configuration: .ephemeral)
            task = session.webSocketTask(with: url)
            task.maximumMessageSize = Frame.headerLength + Frame.maxPayload
            let (messages, writes) = AsyncStream.makeStream(of: URLSessionWebSocketTask.Message.self)
            self.writes = writes
            task.resume()
            // The loops end when the connection closes (`close` cancels them).
            let writer = Task { [self] in
                for await message in messages {
                    do {
                        try await task.send(message)
                    } catch {
                        close(.network(error.localizedDescription))
                        return
                    }
                    outbox.written(bytes: Self.size(message))
                }
            }
            let reader = Task { [self] in
                while true {
                    let message: URLSessionWebSocketTask.Message
                    do {
                        message = try await task.receive()
                    } catch {
                        close(closeReason(error))
                        return
                    }
                    hearing.withLock { $0.last = .now }
                    guard case .data(let bytes) = message else { continue }  // "pong"
                    let frame: Frame
                    do throws(RCAError) { frame = try Frame.decode(bytes) } catch {
                        close(.channel(error))
                        return
                    }
                    // While the inbox is full nothing is read, pongs included: that time
                    // doesn't count as silence.
                    hearing.withLock { $0.blocked = true }
                    let open = await inbox.push(frame)
                    hearing.withLock { $0 = Hearing(last: .now) }
                    guard open else { return }
                }
            }
            let keepalive = Task { [self] in
                var nextPing = ContinuousClock.now + WebSocketTransport.pingInterval
                while true {
                    let silentAt = hearing.withLock { $0.silentAt(limit: WebSocketTransport.silenceLimit) }
                    do {
                        try await Task.sleep(until: min(nextPing, silentAt ?? nextPing))
                    } catch {
                        return
                    }
                    if hearing.withLock({ $0.isSilent(now: .now, limit: WebSocketTransport.silenceLimit) }) {
                        close(.timeout("the relay (no answer for 75 s)"))
                        return
                    }
                    if ContinuousClock.now >= nextPing {
                        send(.string("ping"))
                        nextPing = .now + WebSocketTransport.pingInterval
                    }
                }
            }
            loops.withLock { $0 = [writer, reader, keepalive] }
            // Closed while starting, before `close` could see the loops.
            if inbox.ended != nil { for loop in [writer, reader, keepalive] { loop.cancel() } }
        }

        func send(_ message: URLSessionWebSocketTask.Message) {
            if !outbox.enqueue(bytes: Self.size(message), deliver: { writes.yield(message) }) {
                close(.network("the connection does not take frames fast enough"))
            }
        }

        func flush() async throws(ConnectionError) {
            try await outbox.flush()
        }

        func close(_ reason: ConnectionError) {
            guard inbox.finish(reason) else { return }
            writes.finish()
            for loop in loops.withLock({ $0 }) { loop.cancel() }
            outbox.finish(reason)
            task.cancel(with: .normalClosure, reason: nil)
            session.invalidateAndCancel()
        }

        /// Why a receive failed: the relay's close code if it sent one.
        private func closeReason(_ error: any Error) -> ConnectionError {
            let code = task.closeCode.rawValue
            guard code != URLSessionWebSocketTask.CloseCode.invalid.rawValue else {
                return .network(error.localizedDescription)
            }
            return .relayClosed(code: code, reason: task.closeReason.map { String(decoding: $0, as: UTF8.self) } ?? "")
        }

        private static func size(_ message: URLSessionWebSocketTask.Message) -> Int {
            switch message {
            case .data(let d): d.count
            case .string(let s): s.utf8.count
            @unknown default: 0
            }
        }
    }
}

/// When the relay was last heard from, for the keepalive.
struct Hearing {
    var last: ContinuousClock.Instant
    /// The reader is waiting for room to store a frame, so it hears nothing meanwhile.
    var blocked = false

    /// When silence ends the connection, unless something is heard first.
    func silentAt(limit: Duration) -> ContinuousClock.Instant? { blocked ? nil : last + limit }

    func isSilent(now: ContinuousClock.Instant, limit: Duration) -> Bool {
        silentAt(limit: limit).map { now >= $0 } ?? false
    }
}

/// Frames queued for the writer: a bound on what may wait, and `flush`.
final class WriteQueue: Sendable {
    private typealias Waiter = CheckedContinuation<Result<Void, ConnectionError>, Never>

    private struct State {
        /// Frames queued and written since the start.
        var queued: UInt64 = 0
        var written: UInt64 = 0
        /// Bytes queued and not yet written.
        var bytes = 0
        var end: ConnectionError?
        var nextID: UInt64 = 0
        /// Flushes waiting until `written` reaches `upTo`.
        var waiters: [(id: UInt64, upTo: UInt64, waiter: Waiter)] = []
    }

    private let state = Mutex(State())
    private let maxCount: Int
    private let maxBytes: Int

    init(maxCount: Int, maxBytes: Int) {
        self.maxCount = maxCount
        self.maxBytes = maxBytes
    }

    /// Counts a frame about to be written. False if that puts the queue over its bound.
    /// Counts a frame and, if it fits, hands it on with `deliver` under the same lock, so
    /// frames reach the writer in the order they were counted (which `flush` relies on).
    func enqueue(bytes: Int, deliver: () -> Void = {}) -> Bool {
        state.withLock { s in
            s.queued += 1
            s.bytes += bytes
            let fits = s.queued - s.written <= UInt64(maxCount) && s.bytes <= maxBytes
            if fits { deliver() }
            return fits
        }
    }

    /// A frame was written.
    func written(bytes: Int) {
        let done = state.withLock { s -> [Waiter] in
            s.written += 1
            s.bytes -= bytes
            let written = s.written
            let done = s.waiters.filter { $0.upTo <= written }.map(\.waiter)
            s.waiters.removeAll { $0.upTo <= written }
            return done
        }
        for w in done { w.resume(returning: .success(())) }
    }

    /// Waits until the frames queued before the call have been written. Throws the reason
    /// the connection ended, or `.closed` if the waiting task is cancelled.
    func flush() async throws(ConnectionError) {
        let id = state.withLock { s in
            s.nextID += 1
            return s.nextID
        }
        let result = await withTaskCancellationHandler {
            await withCheckedContinuation { (c: Waiter) in
                let now = state.withLock { s -> Result<Void, ConnectionError>? in
                    if let end = s.end { return .failure(end) }
                    if s.written >= s.queued { return .success(()) }
                    if Task.isCancelled { return .failure(.closed) }
                    s.waiters.append((id, s.queued, c))
                    return nil
                }
                if let now { c.resume(returning: now) }
            }
        } onCancel: {
            let waiter = state.withLock { s -> Waiter? in
                guard let i = s.waiters.firstIndex(where: { $0.id == id }) else { return nil }
                return s.waiters.remove(at: i).waiter
            }
            waiter?.resume(returning: .failure(.closed))
        }
        try result.get()
    }

    /// The connection ended: waiting flushes fail with `reason`.
    func finish(_ reason: ConnectionError) {
        let waiters = state.withLock { s -> [Waiter] in
            if s.end == nil { s.end = reason }
            defer { s.waiters = [] }
            return s.waiters.map(\.waiter)
        }
        for w in waiters { w.resume(returning: .failure(reason)) }
    }
}

/// A queue with one reader: items wait until read, then the reason the source ended.
///
/// `push` waits while the queue holds `maxCount` items or `maxBytes` (one item always fits),
/// so a source that is read slowly is slowed down instead of filling memory.
final class Inbox<Element: Sendable>: Sendable {
    private typealias Reader = CheckedContinuation<Result<Element, ConnectionError>, Never>

    private struct State {
        var items: [Element] = []
        var bytes = 0
        var end: ConnectionError?
        var reader: Reader?
        /// A `push` waiting for room.
        var writer: CheckedContinuation<Void, Never>?
    }

    private let state = Mutex(State())
    private let maxCount: Int
    private let maxBytes: Int
    private let size: @Sendable (Element) -> Int

    init(maxCount: Int = .max, maxBytes: Int = .max, size: @escaping @Sendable (Element) -> Int = { _ in 0 }) {
        self.maxCount = maxCount
        self.maxBytes = maxBytes
        self.size = size
    }

    private func hasRoom(_ s: State, for item: Element) -> Bool {
        s.end != nil || s.reader != nil || s.items.isEmpty
            || s.items.count < maxCount && s.bytes + size(item) <= maxBytes
    }

    /// Adds an item at once, whatever the bound. Dropped if the source has ended.
    func append(_ item: Element) {
        let reader = state.withLock { s -> Reader? in
            guard s.end == nil else { return nil }
            if let reader = s.reader {
                s.reader = nil
                return reader
            }
            s.items.append(item)
            s.bytes += size(item)
            return nil
        }
        reader?.resume(returning: .success(item))
    }

    /// Adds an item, first waiting for room. One writer at a time. Returns false (dropping
    /// the item) if the source has ended.
    func push(_ item: Element) async -> Bool {
        while !state.withLock({ hasRoom($0, for: item) }) {
            await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in
                let wait = state.withLock { s in
                    guard !hasRoom(s, for: item) else { return false }
                    s.writer = c
                    return true
                }
                if !wait { c.resume() }
            }
        }
        guard ended == nil else { return false }
        append(item)
        return true
    }

    /// Ends the source. Returns false if it had already ended.
    @discardableResult
    func finish(_ reason: ConnectionError) -> Bool {
        let (first, reader, writer) = state.withLock { s -> (Bool, Reader?, CheckedContinuation<Void, Never>?) in
            guard s.end == nil else { return (false, nil, nil) }
            s.end = reason
            defer { (s.reader, s.writer) = (nil, nil) }
            return (true, s.reader, s.writer)
        }
        reader?.resume(returning: .failure(reason))
        writer?.resume()
        return first
    }

    var ended: ConnectionError? { state.withLock { $0.end } }

    /// The next item, or the reason the source ended. A cancelled wait throws `.closed`.
    func next() async throws(ConnectionError) -> Element {
        let result = await withTaskCancellationHandler {
            await withCheckedContinuation { (c: Reader) in
                let (now, writer) = state.withLock { s -> (Result<Element, ConnectionError>?, CheckedContinuation<Void, Never>?) in
                    // A cancelled reader takes nothing, even if items are waiting.
                    if Task.isCancelled { return (.failure(.closed), nil) }
                    if !s.items.isEmpty {
                        let item = s.items.removeFirst()
                        s.bytes -= size(item)
                        defer { s.writer = nil }
                        return (.success(item), s.writer)
                    }
                    if let end = s.end { return (.failure(end), nil) }
                    precondition(s.reader == nil, "one reader at a time")
                    s.reader = c
                    return (nil, s.writer.take())
                }
                writer?.resume()
                if let now { c.resume(returning: now) }
            }
        } onCancel: {
            let reader = state.withLock { s in s.reader.take() }
            reader?.resume(returning: .failure(.closed))
        }
        return try result.get()
    }
}

/// The relay's endpoints.
enum RelayEndpoint {
    /// The WebSocket URL of `path` on the relay at `base` (http, https, ws or wss).
    static func url(_ base: String, path: String) throws(ConnectionError) -> URL {
        guard var parts = URLComponents(string: base), parts.host?.isEmpty == false else {
            throw .unexpected("the relay URL is not a URL")
        }
        switch parts.scheme?.lowercased() {
        case "https", "wss": parts.scheme = "wss"
        case "http", "ws": parts.scheme = "ws"
        default: throw .unexpected("the relay URL has an unsupported scheme")
        }
        parts.path = path
        guard let url = parts.url else { throw .unexpected("the relay URL is not a URL") }
        return url
    }
}

/// Runs `body`, closing the transport if it takes longer than `limit`: whatever `body` is
/// waiting for then fails with `.timeout(what)`.
func withDeadline<T>(
    _ transport: any RelayTransport, _ limit: Duration, _ what: String,
    _ body: () async throws(ConnectionError) -> T
) async throws(ConnectionError) -> T {
    // Whichever comes first, the body's end or the deadline, decides.
    let decided = Inbox<Void>()
    let timer = Task {
        do { try await Task.sleep(for: limit) } catch { return }
        if decided.finish(.timeout(what)) { transport.close(.timeout(what)) }
    }
    defer { timer.cancel() }
    let result = try await body()
    guard decided.finish(.closed) else { throw .timeout(what) }
    return result
}

extension RelayTransport {
    func send(_ control: Control) {
        // Encoding these enum cases can't fail.
        send(try! Frame.control(control))
    }

    /// Closes the connection and throws if the calling task was cancelled, so that a
    /// cancelled connect never returns a live connection.
    func checkCancellation() throws(ConnectionError) {
        if Task.isCancelled {
            close(.closed)
            throw .closed
        }
    }

    /// The next control message. Data frames are skipped; a relay error is thrown.
    func nextControl() async throws(ConnectionError) -> Control {
        while true {
            let frame = try await receive()
            guard frame.kind == Frame.kindControl else { continue }
            let control: Control
            do throws(RCAError) { control = try frame.controlMessage() } catch { throw .channel(error) }
            if case .error(let code, _, let message) = control { throw .relay(code: code, message: message) }
            return control
        }
    }

    /// The next data payload (a handshake message). Control messages are skipped, except
    /// errors and the daemon going offline, which are thrown.
    func nextData() async throws(ConnectionError) -> Data {
        while true {
            let frame = try await receive()
            if frame.kind == Frame.kindData { return frame.payload }
            switch try? frame.controlMessage() {
            case .error(let code, _, let message): throw .relay(code: code, message: message)
            case .host(online: false): throw .hostOffline
            default: continue
            }
        }
    }

    /// After authenticating: waits for `ready` and checks that the daemon is online.
    func awaitReady() async throws(ConnectionError) {
        guard case .ready = try await nextControl() else { throw .unexpected("expected ready from the relay") }
        guard case .host(let online) = try await nextControl() else {
            throw .unexpected("expected the host state from the relay")
        }
        guard online else { throw .hostOffline }
    }
}
