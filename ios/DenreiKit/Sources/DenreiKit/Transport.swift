import Foundation
import Synchronization

/// A connection that carries frames: each one handshake message or one sealed record
/// (docs/spec/04-transport.md). The local path's TCP connection is one; the internet path's
/// data channel will be another.
protocol FrameTransport: Sendable {
    /// Queues a frame's payload. Frames are written in the order they are queued. Throws,
    /// queueing nothing, once the connection has ended or when the frame doesn't fit the
    /// send queue (which ends the connection). A write that fails later ends the connection,
    /// and `flush` and `receive` report it.
    func send(_ payload: Data) throws(ConnectionError)
    /// Whether the send queue is less than half full, or the connection has ended (`send`
    /// throws then). Records that can wait go only then, so a connection slower than its
    /// sender slows it down: the rest of the queue is for the frames that don't wait.
    var hasRoom: Bool { get }
    /// Waits until `hasRoom`.
    func waitForRoom() async
    /// Waits until every frame queued so far has been written.
    func flush() async throws(ConnectionError)
    /// The next frame's payload. Frames that arrived before the connection ended are
    /// returned first, then the reason it ended. One reader at a time. Cancelling the waiting
    /// task closes the connection.
    func receive() async throws(ConnectionError) -> Data
    /// Ends the connection. The first reason given is the one `receive` reports.
    func close(_ reason: ConnectionError)
    /// The peer's address as `host:port`, once connected, if the path has one.
    var remoteAddress: String? { get }
    /// Reports received bytes to `hearing` as they arrive, including those of a frame that
    /// is still incomplete, so a large frame arriving steadily isn't silence.
    func observe(_ hearing: HearingClock)
}

extension FrameTransport {
    var remoteAddress: String? { nil }
    var hasRoom: Bool { true }
    func waitForRoom() async {}
    func observe(_ hearing: HearingClock) {}
}

/// When the peer was last heard from, for the silence limit
/// (docs/spec/04-transport.md#limits): nothing heard for the limit, or a frame that hasn't
/// arrived whole within it, ends the connection.
struct Hearing {
    var last: ContinuousClock.Instant
    /// When the first bytes of a frame that is still incomplete arrived.
    var frameStart: ContinuousClock.Instant?
    /// The reader is waiting for room to store a message, so it hears nothing meanwhile.
    var blocked = false

    /// When silence ends the connection, unless something is heard first.
    func silentAt(limit: Duration) -> ContinuousClock.Instant? {
        guard !blocked else { return nil }
        // A frame under way started before the last bytes: its own deadline comes first.
        return (frameStart ?? last) + limit
    }

    func isSilent(now: ContinuousClock.Instant, limit: Duration) -> Bool {
        silentAt(limit: limit).map { now >= $0 } ?? false
    }
}

/// A `Hearing` shared between a reading loop and a timer.
final class HearingClock: Sendable {
    private let state = Mutex(Hearing(last: .now))

    func withLock<R>(_ body: (inout Hearing) -> R) -> R {
        state.withLock { body(&$0) }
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
        /// Waiting until the queue is less than half full, or ended.
        var roomWaiters: [CheckedContinuation<Void, Never>] = []
    }

    private let state = Mutex(State())
    private let maxCount: Int
    private let maxBytes: Int

    init(maxCount: Int, maxBytes: Int) {
        self.maxCount = maxCount
        self.maxBytes = maxBytes
    }

    /// Counts a frame about to be written and, if it fits, hands it on with `deliver` under
    /// the same lock, so frames reach the writer in the order they were counted (which
    /// `flush` relies on). False if the frame puts the queue over its bound.
    func enqueue(bytes: Int, deliver: () -> Void = {}) -> Bool {
        state.withLock { s in
            s.queued += 1
            s.bytes += bytes
            let fits = s.queued - s.written <= UInt64(maxCount) && s.bytes <= maxBytes
            if fits { deliver() }
            return fits
        }
    }

    /// Whether the queue is less than half full, in frames and in bytes, or has ended.
    var hasRoom: Bool { state.withLock { roomy($0) } }

    private func roomy(_ s: State) -> Bool {
        s.end != nil || s.queued - s.written < UInt64(maxCount / 2) && s.bytes < maxBytes / 2
    }

    /// Waits until `hasRoom`.
    func waitForRoom() async {
        await withCheckedContinuation { c in
            let now = state.withLock { s in
                if roomy(s) { return true }
                s.roomWaiters.append(c)
                return false
            }
            if now { c.resume() }
        }
    }

    /// A frame was written.
    func written(bytes: Int) {
        let (done, room) = state.withLock { s -> ([Waiter], [CheckedContinuation<Void, Never>]) in
            s.written += 1
            s.bytes -= bytes
            let written = s.written
            let done = s.waiters.filter { $0.upTo <= written }.map(\.waiter)
            s.waiters.removeAll { $0.upTo <= written }
            guard roomy(s) else { return (done, []) }
            defer { s.roomWaiters = [] }
            return (done, s.roomWaiters)
        }
        for w in done { w.resume(returning: .success(())) }
        for w in room { w.resume() }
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

    /// The connection ended: waiting flushes fail with `reason`, and waits for room end.
    func finish(_ reason: ConnectionError) {
        let (waiters, room) = state.withLock { s in
            if s.end == nil { s.end = reason }
            defer { (s.waiters, s.roomWaiters) = ([], []) }
            return (s.waiters.map(\.waiter), s.roomWaiters)
        }
        for w in waiters { w.resume(returning: .failure(reason)) }
        for w in room { w.resume() }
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

    /// The size of the items waiting, by `size`.
    var bytes: Int { state.withLock { $0.bytes } }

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

/// Runs `body`, closing the transport if it takes longer than `limit`: whatever `body` is
/// waiting for then fails with `.timeout(what)`.
func withDeadline<T>(
    _ transport: any FrameTransport, _ limit: Duration, _ what: String,
    _ body: () async throws(ConnectionError) -> T
) async throws(ConnectionError) -> T {
    try await withDeadline(limit, what, onTimeout: { transport.close($0) }, body)
}

/// Runs `body`, calling `onTimeout` if it takes longer than `limit`. `onTimeout` must make
/// whatever `body` waits for fail (by closing the connection); the call then throws
/// `.timeout(what)` whatever `body` threw.
func withDeadline<T>(
    _ limit: Duration, _ what: String, onTimeout: @escaping @Sendable (ConnectionError) -> Void,
    _ body: () async throws(ConnectionError) -> T
) async throws(ConnectionError) -> T {
    // Whichever comes first, the body's end or the deadline, decides.
    let decided = Inbox<Void>()
    let timer = Task {
        do { try await Task.sleep(for: limit) } catch { return }
        if decided.finish(.timeout(what)) { onTimeout(.timeout(what)) }
    }
    defer { timer.cancel() }
    let result: T
    do throws(ConnectionError) {
        result = try await body()
    } catch {
        throw decided.finish(.closed) ? error : .timeout(what)
    }
    guard decided.finish(.closed) else { throw .timeout(what) }
    return result
}

extension FrameTransport {
    /// Closes the connection and throws if the calling task was cancelled, so that a
    /// cancelled connect never returns a live connection.
    func checkCancellation() throws(ConnectionError) {
        if Task.isCancelled {
            close(.closed)
            throw .closed
        }
    }
}
