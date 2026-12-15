import Foundation

/// Hands the APNs registration and received pushes to the daemon, one request at a time and
/// in order. After every (re)start of the daemon its latest `push_token` goes first, then
/// the pushes that waited, oldest first.
///
/// Every `push_token` carries a `seq` higher than any before it (`PushSequence`), and the
/// daemon applies only one higher than the last it applied. A request that timed out here
/// and reaches the daemon late therefore never replaces a newer token.
public actor PushRelay {
    public enum TokenOutcome: Sendable, Equatable {
        case sent
        /// The daemon doesn't take the app's requests yet.
        case unsupported
        case failed(String)
    }

    public struct Limits: Sendable {
        public var maxPushes: Int
        public var maxAge: Duration
        /// Before trying a request again that found no daemon.
        public var retryDelay: Duration
        /// Before sending a token again that the daemon refused.
        public var refusedTokenDelay: Duration

        public init(
            maxPushes: Int = 64, maxAge: Duration = .seconds(600), retryDelay: Duration = .seconds(1),
            refusedTokenDelay: Duration = .seconds(30)
        ) {
            self.maxPushes = maxPushes
            self.maxAge = maxAge
            self.retryDelay = retryDelay
            self.refusedTokenDelay = refusedTokenDelay
        }
    }

    /// Sends the registration with the given `seq`. Tells which daemon process answered,
    /// if one did, and the error, if any.
    public typealias SendToken =
        @Sendable (PushRegistration, Int64) async -> (peer: ProcessIdentity?, error: ControlError?)
    /// Sends a push to the given daemon process only, failing with
    /// `ControlError.daemonChanged` if another one answers.
    public typealias SendPush = @Sendable (JSONValue, ProcessIdentity) async throws(ControlError) -> Void
    /// The app's own next `seq`, higher than every one it took before; `nil` when there is
    /// none left (`PushSequence.next`). A daemon's higher floor isn't part of it.
    public typealias NextSeq = @Sendable () -> Int64?

    private let sendToken: SendToken
    private let sendPush: SendPush
    private let nextSeq: NextSeq
    private let limits: Limits
    private let onToken: @Sendable (TokenOutcome) async -> Void
    private let note: @Sendable (String) -> Void

    private var token: PushRegistration?
    /// The token still has to go to the current daemon.
    private var tokenDue = false
    /// The daemon process that took the token. Pushes go to it only, and only once it is
    /// known: a token taken by a process the app can't identify is sent again.
    private var tokenPeer: ProcessIdentity?
    /// Connections one daemon process closed before answering `push_token`, in a row:
    /// any other outcome starts the count again.
    private var tokenClosures: (peer: ProcessIdentity, count: Int)?
    /// The `seq` a daemon said it had applied when it refused one as stale, and which
    /// daemon process said so. It lifts only the requests that go to that daemon: another
    /// one starts from the app's own sequence again.
    private var floor: (peer: ProcessIdentity?, seq: Int64)?
    /// The daemon process that answered the last `push_token`, which the next one most
    /// likely reaches too.
    private var lastTokenPeer: ProcessIdentity?
    private var pushes: [(id: Int, payload: JSONValue, received: ContinuousClock.Instant)] = []
    private var nextID = 0
    /// A daemon answers; requests go out.
    private var ready = false
    /// Whether the current daemon takes the app's requests, once known.
    private var supported: Bool?
    private var pumping = false

    /// A daemon that closes this many `push_token` connections in a row without an answer
    /// predates the app's requests (such a daemon drops them unanswered).
    static let closuresMeaningUnsupported = 3

    public init(
        limits: Limits = Limits(),
        sendToken: @escaping SendToken,
        sendPush: @escaping SendPush,
        nextSeq: @escaping NextSeq,
        onToken: @escaping @Sendable (TokenOutcome) async -> Void = { _ in },
        note: @escaping @Sendable (String) -> Void = { _ in }
    ) {
        self.limits = limits
        self.sendToken = sendToken
        self.sendPush = sendPush
        self.nextSeq = nextSeq
        self.onToken = onToken
        self.note = note
    }

    /// The registration changed (or its outcome became known). The same one again changes
    /// nothing: it is already sent, or on its way.
    public func setToken(_ registration: PushRegistration) {
        guard registration != token else { return }
        token = registration
        tokenDue = true
        pump()
    }

    /// A push the app received, kept until a daemon takes it.
    public func received(_ payload: JSONValue) {
        dropExpired()
        if pushes.count >= limits.maxPushes {
            pushes.removeFirst(pushes.count - limits.maxPushes + 1)
            note("dropped the oldest waiting push: more than \(limits.maxPushes) waited")
        }
        nextID += 1
        pushes.append((nextID, payload, .now))
        pump()
    }

    /// A daemon (re)started and answers: it hears the token first.
    public func daemonReady() {
        ready = true
        newDaemon()
        pump()
    }

    /// The daemon went away; requests wait for the next one.
    public func daemonLost() {
        ready = false
    }

    /// Pushes still waiting (for tests and diagnostics).
    public var waiting: Int { pushes.count }

    private func newDaemon() {
        supported = nil
        tokenPeer = nil
        tokenClosures = nil
        floor = nil
        lastTokenPeer = nil
        if token != nil { tokenDue = true }
    }

    private func dropExpired() {
        let now = ContinuousClock.now
        let before = pushes.count
        pushes.removeAll { now - $0.received > limits.maxAge }
        if pushes.count < before {
            note("dropped \(before - pushes.count) push(es) that waited too long for the daemon")
        }
    }

    private func remove(_ id: Int) {
        pushes.removeAll { $0.id == id }
    }

    private func pump() {
        guard !pumping, ready else { return }
        pumping = true
        Task { await run() }
    }

    private func pause() async {
        try? await Task.sleep(for: limits.retryDelay)
    }

    /// Sent again, unless a newer one came meanwhile (that one is due already).
    private func again(_ registration: PushRegistration) {
        if token == registration { tokenDue = true }
    }

    private func run() async {
        defer { pumping = false }
        while ready {
            if tokenDue, let registration = token {
                tokenDue = false
                await deliver(registration)
                continue
            }
            dropExpired()
            if supported == false, !pushes.isEmpty {
                note("dropped \(pushes.count) push(es): this daemon doesn't take them")
                pushes.removeAll()
                return
            }
            // Pushes follow the registration: until this daemon has taken it, they wait.
            guard let peer = tokenPeer, let first = pushes.first else { return }
            // The list may change while the request runs: the push is found again by its id.
            let done = first.id
            do {
                try await sendPush(first.payload, peer)
                remove(done)
            } catch .daemonChanged {
                // Another daemon answers now: it hears the token before this push.
                newDaemon()
            } catch .notRunning, .closed, .timedOut {
                await pause()
            } catch .failed(let why) where why == "busy" {
                // The daemon has enough pushes at hand; this one waits its turn.
                await pause()
            } catch .unsupported {
                note("dropped a push: the daemon doesn't take pushes")
                remove(done)
            } catch {
                note("the daemon refused a push: \(error.localizedDescription)")
                remove(done)
            }
        }
    }

    private func deliver(_ registration: PushRegistration) async {
        // A floor counts only for the daemon that reported it.
        let lift = floor.flatMap { $0.peer == lastTokenPeer ? $0.seq : nil }
        guard lift != .max, let own = nextSeq() else {
            // Not sent again by itself: only a newer registration or daemon tries again.
            note("no push_token seq is left for this daemon")
            await onToken(.failed("The push registration's sequence number can't go higher."))
            return
        }
        let seq = max(own, lift.map { $0 + 1 } ?? own)
        let (peer, error) = await sendToken(registration, seq)
        if error != .closed { tokenClosures = nil }
        if error != .notRunning {
            if peer != lastTokenPeer { floor = nil }
            lastTokenPeer = peer
        }
        switch error {
        case nil:
            supported = true
            guard let peer else {
                // Taken, but by a process that can't be told apart from a later one.
                note("the daemon that took the push registration can't be identified; sending it again")
                again(registration)
                await pause()
                return
            }
            tokenPeer = peer
            await onToken(.sent)
        case .stale(let applied)?:
            // The latest request is refused only if something else numbered its requests
            // higher (another copy of the app, or a clock set back): continue above it.
            note("the daemon has push registration \(applied) already; sending this one above it")
            floor = (peer, max(applied, floor?.seq ?? 0))
            again(registration)
        case .unsupported?:
            supported = false
            await onToken(.unsupported)
        case .closed?:
            // The daemon ended during the request, or it is one that drops the app's
            // requests unanswered: only the same process doing it again in a row tells.
            // A closure by a process that can't be identified ends the streak too.
            if let peer {
                let count = tokenClosures?.peer == peer ? tokenClosures!.count + 1 : 1
                tokenClosures = (peer, count)
            } else {
                tokenClosures = nil
            }
            if let closures = tokenClosures, closures.count >= Self.closuresMeaningUnsupported {
                supported = false
                await onToken(.unsupported)
            } else {
                again(registration)
                await pause()
            }
        case .timedOut?, .notRunning?, .daemonChanged?:
            again(registration)
            await pause()
        case let error?:
            // Refused: pushes wait until a daemon takes a token, as they would mean nothing
            // to it without one.
            await onToken(.failed(error.localizedDescription))
            try? await Task.sleep(for: limits.refusedTokenDelay)
            if ready { again(registration) }
        }
    }
}

/// The `seq` of the app's `push_token` requests: higher than every one before, across
/// restarts of the app too, as the app keeps the last one. The daemon takes 1 to
/// `Int64.max`.
public enum PushSequence {
    /// The larger of the current time in milliseconds, `last` + 1 and `above` + 1; `nil`
    /// once `last` or `above` is `Int64.max`, as nothing is higher.
    public static func next(last: Int64, above: Int64 = 0, now: Date = .now) -> Int64? {
        guard last < .max, above < .max else { return nil }
        let ms = now.timeIntervalSince1970 * 1000
        // Saturated: a clock past the range gives the highest, never a trap.
        let clock: Int64 = ms >= 9.2e18 ? .max : ms > 0 ? Int64(ms) : 0
        return max(clock, last + 1, above + 1, 1)
    }
}
