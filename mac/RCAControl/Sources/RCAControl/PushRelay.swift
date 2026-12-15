import Foundation

/// Hands the APNs registration and received pushes to the daemon, one request at a time and
/// in order. After every (re)start of the daemon its latest `push_token` goes first, then
/// the pushes that waited, oldest first. A token is never followed by an older one.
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

    /// Returns the daemon process that took the token, if known.
    public typealias SendToken = @Sendable (PushRegistration) async throws(ControlError) -> pid_t?
    /// Sends a push to the given daemon process only, failing with
    /// `ControlError.daemonChanged` if another one answers.
    public typealias SendPush = @Sendable (JSONValue, pid_t?) async throws(ControlError) -> Void

    private let sendToken: SendToken
    private let sendPush: SendPush
    private let limits: Limits
    private let onToken: @Sendable (TokenOutcome) async -> Void
    private let note: @Sendable (String) -> Void

    private var token: PushRegistration?
    /// The token still has to go to the current daemon.
    private var tokenDue = false
    /// The daemon process that took the token; pushes go to it only.
    private var tokenPeer: pid_t?
    /// The current daemon took the token: pushes may follow.
    private var tokenTaken = false
    /// Connections the current daemon closed before answering `push_token`, in a row.
    private var tokenClosures = 0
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
        onToken: @escaping @Sendable (TokenOutcome) async -> Void = { _ in },
        note: @escaping @Sendable (String) -> Void = { _ in }
    ) {
        self.limits = limits
        self.sendToken = sendToken
        self.sendPush = sendPush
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
        tokenTaken = false
        tokenClosures = 0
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

    private func run() async {
        defer { pumping = false }
        while ready {
            if tokenDue, let registration = token {
                tokenDue = false
                do {
                    tokenPeer = try await sendToken(registration)
                    tokenTaken = true
                    supported = true
                    tokenClosures = 0
                    await onToken(.sent)
                } catch .unsupported {
                    supported = false
                    await onToken(.unsupported)
                } catch .closed {
                    // The daemon ended during the request, or it is one that drops the app's
                    // requests unanswered.
                    tokenClosures += 1
                    if tokenClosures >= Self.closuresMeaningUnsupported {
                        supported = false
                        await onToken(.unsupported)
                    } else {
                        if token == registration { tokenDue = true }
                        await pause()
                    }
                } catch .notRunning, .timedOut, .daemonChanged {
                    // Another daemon may answer next: its connections count afresh.
                    tokenClosures = 0
                    // Sent again, unless a newer one came meanwhile.
                    if token == registration { tokenDue = true }
                    await pause()
                } catch {
                    // Refused: pushes wait until a daemon takes a token, as they would
                    // mean nothing to it without one.
                    await onToken(.failed(error.localizedDescription))
                    try? await Task.sleep(for: limits.refusedTokenDelay)
                    if token == registration, ready { tokenDue = true }
                }
                continue
            }
            dropExpired()
            if supported == false, !pushes.isEmpty {
                note("dropped \(pushes.count) push(es): this daemon doesn't take them")
                pushes.removeAll()
                return
            }
            // Pushes follow the registration: until this daemon has taken it, they wait.
            guard tokenTaken, let first = pushes.first else { return }
            // The list may change while the request runs: the push is found again by its id.
            let done = first.id
            do {
                try await sendPush(first.payload, tokenPeer)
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
}
