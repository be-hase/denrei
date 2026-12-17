import DenreiRtc
import Foundation
import Synchronization

/// Why `denrei-rtc` closed an attempt (docs/spec/04-transport.md#denrei-rtc).
public enum RtcReason: Int32, Sendable, CustomStringConvertible {
    case none = 0
    /// `open_by` passed before the data channel opened.
    case notConnected = 1
    case fingerprint = 2
    /// The path was lost after the channel opened and didn't come back within 10 s.
    case disconnected = 3
    case peerClosed = 4
    case protocolViolation = 5
    case flooding = 6
    case sendQueueFull = 7
    case noCandidates = 8
    case `internal` = 9
    /// Closed by this side.
    case local = 10

    public var description: String {
        switch self {
        case .none: "none"
        case .notConnected: "not_connected"
        case .fingerprint: "fingerprint"
        case .disconnected: "disconnected"
        case .peerClosed: "peer_closed"
        case .protocolViolation: "protocol"
        case .flooding: "flooding"
        case .sendQueueFull: "send_queue_full"
        case .noCandidates: "no_candidates"
        case .internal: "internal"
        case .local: "local"
        }
    }

    /// What the attempt's end means for the channel on top.
    var connectionError: ConnectionError {
        switch self {
        case .local: .closed
        case .peerClosed: .disconnected
        case .disconnected: .network("the internet path was lost")
        default: .network("internet path: \(self)")
        }
    }
}

/// One `denrei-rtc` instance: a thread that runs every attempt, behind the C ABI
/// (docs/spec/04-transport.md#denrei-rtc).
///
/// The instance's callback context is retained until `denrei-rtc` delivers `released`, its last
/// event, and nothing else frees it. Closing attempts and freeing the instance run on one
/// serial queue of their own, never from the callback. Dropping the instance frees it; its
/// attempts hold it, so that happens once they are gone too.
public final class RtcInstance: Sendable {
    /// The interface names given at the start, and the STUN servers (`stun:host:port`).
    public struct Config: Sendable {
        public var stun: [String]?
        public var interfaces: [String]?
        /// Other keys, for test builds of `denrei-rtc` only.
        public var extra: [String: Bool] = [:]

        public init(stun: [String]? = nil, interfaces: [String]? = nil, extra: [String: Bool] = [:]) {
            self.stun = stun
            self.interfaces = interfaces
            self.extra = extra
        }

        var json: Data {
            var fields: [(String, JSONText)] = []
            if let stun { fields.append(("stun", .array(stun.map { .string($0) }))) }
            if let interfaces { fields.append(("interfaces", .array(interfaces.map { .string($0) }))) }
            for key in extra.keys.sorted() { fields.append((key, .bool(extra[key]!))) }
            return Data(JSONText.object(fields).serialized.utf8)
        }
    }

    public enum Role: Int32, Sendable {
        case device = 0
        case host = 1
    }

    /// Closes and frees, in the order they were asked for.
    static let teardown = DispatchQueue(label: "denrei.rtc.teardown")

    let id: UInt64
    private let router: Router

    /// Starts an instance. Throws if `denrei-rtc` refuses the configuration (a key it doesn't
    /// know, such as a test switch in a build without it) or can't start its thread.
    public init(config: Config = Config()) throws(ConnectionError) {
        let router = Router()
        let context = Unmanaged.passRetained(router)
        let json = [UInt8](config.json)
        let id = json.withUnsafeBufferPointer { b in
            denrei_rtc_new(b.baseAddress, b.count, rtcCallback, context.toOpaque())
        }
        guard id != 0 else {
            // No event ever comes for an instance that didn't start.
            context.release()
            throw .network("the internet path can't start (denrei-rtc refused its configuration)")
        }
        self.id = id
        self.router = router
    }

    deinit {
        let id = id
        Self.teardown.async { _ = denrei_rtc_free(id) }
    }

    /// The callback's context, for tests.
    var routerForTests: Router { router }

    /// The interface names for later attempts, in the order `NWPathMonitor` reports them.
    public func setInterfaces(_ names: [String]) {
        let json = [UInt8](JSONText.array(names.map { .string($0) }).serialized.utf8)
        let code = json.withUnsafeBufferPointer { denrei_rtc_set_interfaces(id, $0.baseAddress, $0.count) }
        if code != DENREI_RTC_OK { Rtc.log("cannot set the interfaces: \(Rtc.describe(code))") }
    }

    /// Starts an attempt, which gathers its candidates at once. Its channel must open within
    /// `openWithin`, or it closes with `not_connected`.
    public func begin(role: Role = .device, openWithin: Duration) throws(ConnectionError) -> RtcAttempt {
        var code: Int32 = DENREI_RTC_OK
        // The table is held while `denrei-rtc` hands out the id, so an event for the attempt that
        // comes at once waits until the attempt is there to take it.
        let attempt = router.register { () -> AttemptCore? in
            var attempt: UInt64 = 0
            code = denrei_rtc_begin(id, role.rawValue, Rtc.millis(openWithin), &attempt)
            return code == DENREI_RTC_OK ? AttemptCore(instance: id, attempt: attempt) : nil
        }
        guard let attempt else { throw .network("cannot start an internet attempt: \(Rtc.describe(code))") }
        return RtcAttempt(instance: self, core: attempt)
    }

    /// The object the callback reaches through the context pointer: it routes events to
    /// their attempts.
    final class Router: Sendable {
        private struct State {
            var attempts: [UInt64: AttemptCore] = [:]
            var released = false
            var waiters: [CheckedContinuation<Void, Never>] = []
        }

        private let state = Mutex(State())

        /// Runs `begin` with the table held, and keeps the attempt it starts.
        func register(_ begin: () -> AttemptCore?) -> AttemptCore? {
            state.withLock { s in
                guard let core = begin() else { return nil }
                s.attempts[core.attempt] = core
                return core
            }
        }

        /// On the `denrei-rtc` thread: copies what the event carries and returns.
        func deliver(_ event: UnsafePointer<denrei_rtc_event>) {
            let e = event.pointee
            if e.kind == DENREI_RTC_EVENT_RELEASED {
                let (attempts, waiters) = state.withLock { s in
                    s.released = true
                    defer { (s.attempts, s.waiters) = ([:], []) }
                    return (Array(s.attempts.values), s.waiters)
                }
                // Every attempt has had its `closed` by now; any left over ends here.
                for core in attempts { core.finish(.closed) }
                for w in waiters { w.resume() }
                return
            }
            let bytes = e.len > 0 && e.bytes != nil ? Data(bytes: e.bytes, count: e.len) : Data()
            let core = state.withLock { s in
                e.kind == DENREI_RTC_EVENT_CLOSED ? s.attempts.removeValue(forKey: e.attempt) : s.attempts[e.attempt]
            }
            guard let core else { return }
            switch e.kind {
            case DENREI_RTC_EVENT_GATHERED: core.gatheredIce.append(bytes)
            case DENREI_RTC_EVENT_OPEN: core.openPath.append(String(decoding: bytes, as: UTF8.self))
            case DENREI_RTC_EVENT_FRAME: core.received(bytes)
            case DENREI_RTC_EVENT_WRITTEN: core.written(upTo: e.value)
            case DENREI_RTC_EVENT_CLOSED:
                core.closed(reason: RtcReason(rawValue: e.reason) ?? .internal, detail: String(decoding: bytes, as: UTF8.self))
            default: break
            }
        }

        var isReleased: Bool { state.withLock { $0.released } }

        func waitReleased() async {
            await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in
                let now = state.withLock { s in
                    if s.released { return true }
                    s.waiters.append(c)
                    return false
                }
                if now { c.resume() }
            }
        }
    }
}

/// The C callback: `context` is the instance's `Router`, retained until `released`.
private let rtcCallback: denrei_rtc_callback = { context, event in
    guard let context, let event else { return }
    let router = Unmanaged<RtcInstance.Router>.fromOpaque(context)
    router.takeUnretainedValue().deliver(event)
    // The last event of the instance: nothing calls back with this context again.
    if event.pointee.kind == DENREI_RTC_EVENT_RELEASED { router.release() }
}

enum Rtc {
    /// A relative deadline in milliseconds, as the ABI takes it.
    static func millis(_ d: Duration) -> UInt32 {
        let ms = d.components.seconds * 1000 + d.components.attoseconds / 1_000_000_000_000_000
        return UInt32(clamping: max(0, ms))
    }

    static func describe(_ code: Int32) -> String {
        switch code {
        case DENREI_RTC_OK: "ok"
        case DENREI_RTC_CLOSED: "closed"
        case DENREI_RTC_BUSY: "busy"
        case DENREI_RTC_INVALID: "invalid"
        case DENREI_RTC_REFUSED: "refused"
        case DENREI_RTC_POISONED: "poisoned"
        default: "error \(code)"
        }
    }

    /// Where the wrapper reports what it can't hand to a caller.
    nonisolated(unsafe) static var log: @Sendable (String) -> Void = { _ in }
}

/// An attempt's state, which the callback updates. Held by the instance's table until the
/// attempt's `closed`, and by the `RtcAttempt`.
final class AttemptCore: Sendable {
    let instance: UInt64
    let attempt: UInt64
    /// The `gathered` event's ice JSON.
    let gatheredIce = Inbox<Data>()
    /// The `open` event's selected pair.
    let openPath = Inbox<String>()
    /// Received frames. `denrei-rtc` bounds what is delivered and not yet consumed.
    let frames = Inbox<Data>()
    /// Frames waiting for SCTP, as on the local path; at most what `denrei-rtc` queues.
    let outbox = WriteQueue(maxCount: RtcAttempt.sendQueue.count, maxBytes: RtcAttempt.sendQueue.bytes)
    private struct Sent {
        /// Sizes of the frames handed to `denrei-rtc`, oldest first, not yet reported written.
        var sizes: [Int] = []
        var written: UInt64 = 0
    }
    private let sent = Mutex(Sent())
    let hearing = Mutex<HearingClock?>(nil)
    /// Why it ended, once it has: `denrei-rtc`'s reason, or this side's.
    let end = Mutex<(reason: RtcReason, detail: String)?>(nil)

    init(instance: UInt64, attempt: UInt64) {
        self.instance = instance
        self.attempt = attempt
    }

    func received(_ frame: Data) {
        if let clock = hearing.withLock({ $0 }) { clock.withLock { $0.last = .now } }
        frames.append(frame)
    }

    /// Hands a frame of `bytes` to `denrei-rtc` with `call`, counted in the outbox. Its size is
    /// noted before `call`, under the lock `written` takes: `denrei-rtc` may report the frame
    /// written before `call` returns, from its own thread. A frame `denrei-rtc` refused is taken
    /// back out; it is the last noted, and `written` never counts it. Returns whether the
    /// frame fit the outbox, and `call`'s code.
    func send(bytes: Int, _ call: () -> Int32) -> (fits: Bool, code: Int32) {
        var code: Int32 = DENREI_RTC_OK
        let fits = outbox.enqueue(bytes: bytes) {
            sent.withLock { $0.sizes.append(bytes) }
            code = call()
            if code != DENREI_RTC_OK { sent.withLock { _ = $0.sizes.popLast() } }
        }
        return (fits, code)
    }

    /// The sizes noted and not yet reported written, for tests.
    var pendingSizes: [Int] { sent.withLock { $0.sizes } }

    /// The first `n` frames have been handed to SCTP whole.
    func written(upTo n: UInt64) {
        let done = sent.withLock { s -> [Int] in
            var done: [Int] = []
            while s.written < n, !s.sizes.isEmpty {
                done.append(s.sizes.removeFirst())
                s.written += 1
            }
            return done
        }
        for bytes in done { outbox.written(bytes: bytes) }
    }

    func closed(reason: RtcReason, detail: String) {
        end.withLock { if $0 == nil { $0 = (reason, detail) } }
        finish(reason.connectionError)
    }

    /// Ends everything waiting on the attempt with `reason`.
    func finish(_ reason: ConnectionError) {
        end.withLock { if $0 == nil { $0 = (.local, "") } }
        gatheredIce.finish(reason)
        openPath.finish(reason)
        frames.finish(reason)
        outbox.finish(reason)
    }
}

/// One internet attempt of `denrei-rtc`: it gathers, takes the peer's `ice`, and once its data
/// channel is open carries frames as a `FrameTransport`, so a `ChannelSession` runs over it
/// as over TCP.
///
/// A received frame is acknowledged to `denrei-rtc` (`consumed`) when the reader asks for the
/// next one: the session's reading loop asks only once the frame before is in its own bounded
/// queue, so `denrei-rtc`'s bound on unconsumed frames covers the handoff. Dropping the attempt
/// closes it.
public final class RtcAttempt: FrameTransport {
    /// Frames waiting for SCTP: `denrei-rtc` queues at most 256.
    static let sendQueue = (count: 256, bytes: 8 * 1024 * 1024)

    let instance: RtcInstance
    let core: AttemptCore
    /// A frame was handed to the reader and not yet acknowledged.
    private let unacknowledged = Mutex(false)
    private let closing = Mutex(false)

    init(instance: RtcInstance, core: AttemptCore) {
        self.instance = instance
        self.core = core
    }

    deinit {
        close(.closed)
    }

    /// The attempt's own `ice`, once gathering has ended (at most 2 s).
    public func gathered() async throws(ConnectionError) -> Ice {
        let json = try await core.gatheredIce.next()
        do throws(DenreiError) { return try Ice(json: json) } catch {
            close(.unexpected("denrei-rtc gathered a malformed ice"))
            throw .unexpected("denrei-rtc gathered a malformed ice")
        }
    }

    /// Applies the peer's `ice`; the channel must then open within `openWithin` (which can
    /// only bring the deadline closer).
    public func apply(remote ice: Ice, openWithin: Duration) throws(ConnectionError) {
        let json = [UInt8](ice.json)
        let code = json.withUnsafeBufferPointer {
            denrei_rtc_apply_remote(instance.id, core.attempt, $0.baseAddress, $0.count, Rtc.millis(openWithin))
        }
        guard code == DENREI_RTC_OK else {
            let error = ConnectionError.network("denrei-rtc refused the Mac's answer: \(Rtc.describe(code))")
            close(error)
            throw error
        }
    }

    /// Waits for the data channel to open; returns the selected candidate pair. An attempt
    /// that can't open by its deadline throws `.noDirectPath` with `denrei-rtc`'s detail.
    public func opened() async throws(ConnectionError) -> String {
        do {
            return try await core.openPath.next()
        } catch {
            if Task.isCancelled { close(.closed) }
            if case (.notConnected, let detail)? = core.end.withLock({ $0 }) { throw .noDirectPath(detail) }
            throw error
        }
    }

    /// Why `denrei-rtc` closed the attempt, if it has.
    public var closeReason: (reason: RtcReason, detail: String)? { core.end.withLock { $0 } }

    // MARK: FrameTransport

    func send(_ payload: Data) throws(ConnectionError) {
        if let ended = core.frames.ended { throw ended }
        guard payload.count <= LocalFrame.maxPayload else {
            close(.channel(.tooLarge))
            throw .channel(.tooLarge)
        }
        let bytes = [UInt8](payload)
        let (fits, code) = core.send(bytes: payload.count) {
            bytes.withUnsafeBufferPointer { denrei_rtc_send(instance.id, core.attempt, $0.baseAddress, $0.count) }
        }
        guard fits else {
            let reason = ConnectionError.network("the internet path does not take frames fast enough")
            close(reason)
            throw core.frames.ended ?? reason
        }
        guard code == DENREI_RTC_OK else {
            let reason = core.frames.ended ?? ConnectionError.network("denrei-rtc refused a frame: \(Rtc.describe(code))")
            close(reason)
            throw reason
        }
    }

    var hasRoom: Bool { core.outbox.hasRoom }
    func waitForRoom() async { await core.outbox.waitForRoom() }
    public func flush() async throws(ConnectionError) { try await core.outbox.flush() }

    public func receive() async throws(ConnectionError) -> Data {
        if unacknowledged.withLock({ $0 }) {
            unacknowledged.withLock { $0 = false }
            _ = denrei_rtc_consumed(instance.id, core.attempt, 1)
        }
        do {
            let frame = try await core.frames.next()
            unacknowledged.withLock { $0 = true }
            return frame
        } catch {
            if Task.isCancelled { close(.closed) }
            throw error
        }
    }

    public func close(_ reason: ConnectionError) {
        let first = closing.withLock { c in
            defer { c = true }
            return !c
        }
        core.finish(reason)
        guard first else { return }
        let (id, attempt) = (instance.id, core.attempt)
        // Holds the instance until the close has gone out, so a free can't overtake it.
        RtcInstance.teardown.async { [instance] in
            _ = denrei_rtc_close(id, attempt)
            _ = instance
        }
    }

    func observe(_ hearing: HearingClock) { core.hearing.withLock { $0 = hearing } }
}
