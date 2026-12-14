import Foundation
import Synchronization

/// A connection to the relay that carries frames (docs/spec/04-transport.md#relay).
public protocol RelayTransport: Sendable {
    /// Queues a frame. Frames are written in the order they are queued; after the connection
    /// ends they are dropped, and `receive` reports why it ended.
    func send(_ frame: Frame)
    /// The next frame. Frames that arrived before the connection ended are returned first,
    /// then the reason it ended. One reader at a time.
    func receive() async throws(ConnectionError) -> Frame
    /// Ends the connection. The first reason given is the one `receive` reports.
    func close(_ reason: ConnectionError)
}

/// The relay's WebSocket over `URLSessionWebSocketTask`, with the keepalive of
/// docs/spec/04-transport.md: a text `ping` every 30 s, and 75 s without hearing anything
/// from the relay ends the connection.
public final class WebSocketTransport: RelayTransport {
    public static let pingInterval: Duration = .seconds(30)
    public static let silenceLimit: Duration = .seconds(75)

    private let session: URLSession
    private let task: URLSessionWebSocketTask
    private let inbox = Inbox<Frame>()
    private let outbox: AsyncStream<URLSessionWebSocketTask.Message>.Continuation
    private let lastHeard = Mutex(ContinuousClock.now)
    private let loops = Mutex<[Task<Void, Never>]>([])

    public init(url: URL) {
        session = URLSession(configuration: .ephemeral)
        task = session.webSocketTask(with: url)
        task.maximumMessageSize = Frame.headerLength + Frame.maxPayload
        let (messages, outbox) = AsyncStream.makeStream(of: URLSessionWebSocketTask.Message.self)
        self.outbox = outbox
        task.resume()
        // The loops hold the transport weakly: dropping it closes the connection.
        let writer = Task { [weak self, task] in
            for await message in messages {
                do {
                    try await task.send(message)
                } catch {
                    self?.close(.network(error.localizedDescription))
                    return
                }
            }
        }
        let reader = Task { [weak self, task] in
            while true {
                let message: URLSessionWebSocketTask.Message
                do {
                    message = try await task.receive()
                } catch {
                    self?.close(Self.closeReason(task, error))
                    return
                }
                guard let self else { return }
                lastHeard.withLock { $0 = .now }
                switch message {
                case .data(let bytes):
                    do throws(RCAError) {
                        inbox.push(try Frame.decode(bytes))
                    } catch {
                        close(.channel(error))
                    }
                default:
                    break  // "pong"; the relay sends no other text
                }
            }
        }
        let keepalive = Task { [weak self] in
            var nextPing = ContinuousClock.now + Self.pingInterval
            while let heard = self?.lastHeard.withLock({ $0 }) {
                let silentAt = heard + Self.silenceLimit
                do {
                    try await Task.sleep(until: min(nextPing, silentAt))
                } catch {
                    return
                }
                guard let self else { return }
                if ContinuousClock.now >= lastHeard.withLock({ $0 }) + Self.silenceLimit {
                    close(.timeout("the relay (no answer for 75 s)"))
                    return
                }
                if ContinuousClock.now >= nextPing {
                    outbox.yield(.string("ping"))
                    nextPing = .now + Self.pingInterval
                }
            }
        }
        loops.withLock { $0 = [writer, reader, keepalive] }
    }

    deinit {
        close(.closed)
    }

    public func send(_ frame: Frame) {
        outbox.yield(.data(frame.encode()))
    }

    public func receive() async throws(ConnectionError) -> Frame {
        try await inbox.next()
    }

    public func close(_ reason: ConnectionError) {
        guard inbox.finish(reason) else { return }
        outbox.finish()
        for loop in loops.withLock({ $0 }) { loop.cancel() }
        task.cancel(with: .normalClosure, reason: nil)
        session.invalidateAndCancel()
    }

    /// Why a receive failed: the relay's close code if it sent one.
    private static func closeReason(_ task: URLSessionWebSocketTask, _ error: any Error) -> ConnectionError {
        let code = task.closeCode.rawValue
        guard code != URLSessionWebSocketTask.CloseCode.invalid.rawValue else {
            return .network(error.localizedDescription)
        }
        return .relayClosed(code: code, reason: task.closeReason.map { String(decoding: $0, as: UTF8.self) } ?? "")
    }
}

/// Items for one reader: buffered until read, then the reason the source ended.
final class Inbox<Element: Sendable>: Sendable {
    private struct State {
        var items: [Element] = []
        var end: ConnectionError?
        var reader: CheckedContinuation<Result<Element, ConnectionError>, Never>?
    }

    private let state = Mutex(State())

    func push(_ item: Element) {
        let reader = state.withLock { s -> CheckedContinuation<Result<Element, ConnectionError>, Never>? in
            guard s.end == nil else { return nil }
            guard let reader = s.reader else {
                s.items.append(item)
                return nil
            }
            s.reader = nil
            return reader
        }
        reader?.resume(returning: .success(item))
    }

    /// Ends the source. Returns false if it had already ended.
    @discardableResult
    func finish(_ reason: ConnectionError) -> Bool {
        let (first, reader) = state.withLock { s -> (Bool, CheckedContinuation<Result<Element, ConnectionError>, Never>?) in
            guard s.end == nil else { return (false, nil) }
            s.end = reason
            defer { s.reader = nil }
            return (true, s.reader)
        }
        reader?.resume(returning: .failure(reason))
        return first
    }

    var ended: ConnectionError? { state.withLock { $0.end } }

    func next() async throws(ConnectionError) -> Element {
        let result = await withCheckedContinuation { (c: CheckedContinuation<Result<Element, ConnectionError>, Never>) in
            let now = state.withLock { s -> Result<Element, ConnectionError>? in
                if !s.items.isEmpty { return .success(s.items.removeFirst()) }
                if let end = s.end { return .failure(end) }
                precondition(s.reader == nil, "one reader at a time")
                s.reader = c
                return nil
            }
            if let now { c.resume(returning: now) }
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
