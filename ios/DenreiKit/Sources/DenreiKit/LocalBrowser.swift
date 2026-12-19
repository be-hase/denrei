import Foundation
import Network
import Synchronization

/// Finds the daemon on the local network with Bonjour (docs/spec/04-transport.md#discovery).
public enum LocalBrowser {
    /// The mDNS responder refused to browse: the app has no local network access (yet).
    static let policyDenied: Int32 = -65570  // kDNSServiceErr_PolicyDenied
    /// How long browsing goes on past its timeout while the system reports no local network
    /// access, which it also does while its permission prompt waits for an answer.
    public static let permissionWait: Duration = .seconds(60)

    /// The `_denrei._tcp` services whose instance name is one of `tags`, as they appear, for up
    /// to `timeout` (longer while the system asks for local network access; see
    /// `BrowseWindow`). A service that goes away and comes back is yielded again. Stopping
    /// the iteration stops browsing. Throws `ConnectionError.network` if the app may not use
    /// the local network: only after `permissionWait`, since the first browse asks the user.
    public static func candidates(tags: Set<String>, timeout: Duration) -> AsyncThrowingStream<NWEndpoint, any Error> {
        let (stream, continuation) = AsyncThrowingStream.makeStream(of: NWEndpoint.self)
        let changes = changes(tags: tags, window: BrowseWindow(timeout: timeout))
        let task = Task {
            do {
                for try await change in changes {
                    if case .added(let endpoint) = change { continuation.yield(endpoint) }
                }
                continuation.finish()
            } catch {
                continuation.finish(throwing: error)
            }
        }
        continuation.onTermination = { _ in task.cancel() }
        return stream
    }

    /// A matching service appeared, or went away.
    enum Change: Sendable, Equatable {
        case added(NWEndpoint)
        case removed(NWEndpoint)
    }

    /// The matching services as they come and go, until `window` ends.
    static func changes(tags: Set<String>, window: BrowseWindow) -> AsyncThrowingStream<Change, any Error> {
        let (stream, continuation) = AsyncThrowingStream.makeStream(of: Change.self)
        let wanted = Set(tags.map { $0.lowercased() })
        let browser = NWBrowser(for: .bonjour(type: LocalTags.serviceType, domain: nil), using: NWParameters())
        /// The matching services present now.
        let present = Mutex(Set<NWEndpoint>())
        browser.browseResultsChangedHandler = { results, _ in
            let matching = Set(results.compactMap { result -> NWEndpoint? in
                guard case .service(let name, _, _, _) = result.endpoint, wanted.contains(name.lowercased())
                else { return nil }
                return result.endpoint
            })
            let (added, removed) = present.withLock { present in
                defer { present = matching }
                return (matching.subtracting(present), present.subtracting(matching))
            }
            for endpoint in removed { continuation.yield(.removed(endpoint)) }
            for endpoint in added { continuation.yield(.added(endpoint)) }
        }
        browser.stateUpdateHandler = { browserState in
            switch browserState {
            case .ready:
                window.access(denied: false)
            case .waiting(let error):
                // Denied for now, or no network yet: either may pass before the time is up.
                window.access(denied: isDenied(error))
            case .failed(let error):
                continuation.finish(throwing: ConnectionError.network(
                    isDenied(error) ? deniedMessage : error.localizedDescription))
            default:
                break
            }
        }
        let timer = Task {
            while true {
                let (ends, denied) = window.current
                let now = ContinuousClock.now
                if now >= ends {
                    if denied {
                        continuation.finish(throwing: ConnectionError.network(deniedMessage))
                    } else {
                        continuation.finish()
                    }
                    return
                }
                // The window moves when access changes: looked at again in a moment.
                do { try await Task.sleep(until: min(ends, now + .milliseconds(250))) } catch { return }
            }
        }
        continuation.onTermination = { _ in
            timer.cancel()
            browser.cancel()
        }
        browser.start(queue: DispatchQueue(label: "denrei.browse"))
        return stream
    }

    static let deniedMessage = "local network access is off for this app"

    private static func isDenied(_ error: NWError) -> Bool {
        if case .dns(let code) = error { code == policyDenied } else { false }
    }
}

/// When browsing ends: `timeout` after it starts. While the system reports no local network
/// access (as it does while its permission prompt is up), up to `permissionWait` longer;
/// once access is granted, `timeout` after that, so the services have time to show up.
final class BrowseWindow: Sendable {
    private struct State {
        var ends: ContinuousClock.Instant
        var denied = false
    }

    private let timeout: Duration
    private let giveUp: ContinuousClock.Instant
    private let state: Mutex<State>
    private let held: (@Sendable () -> Bool)?

    /// `held` keeps browsing going past the end while it says so, such as while the internet
    /// path is still trying (docs/spec/04-transport.md#choosing-a-path).
    init(
        timeout: Duration, permissionWait: Duration = LocalBrowser.permissionWait, held: (@Sendable () -> Bool)? = nil
    ) {
        let start = ContinuousClock.now
        self.timeout = timeout
        self.held = held
        giveUp = start + timeout + permissionWait
        state = Mutex(State(ends: start + timeout))
    }

    /// When browsing ends as things stand, and whether access is denied for now. While held,
    /// a moment from now at the earliest: looked at again then.
    var current: (ends: ContinuousClock.Instant, denied: Bool) {
        let (ends, denied) = state.withLock { ($0.ends, $0.denied) }
        guard held?() == true else { return (ends, denied) }
        return (max(ends, .now + .seconds(1)), denied)
    }

    /// What the browser says about local network access.
    func access(denied: Bool) {
        state.withLock { s in
            if denied {
                s.denied = true
                s.ends = max(s.ends, giveUp)
            } else if s.denied {
                // Granted: browsing starts over, in effect.
                s.denied = false
                s.ends = .now + timeout
            }
        }
    }
}

/// Connecting over the local path: the candidates found for a set of tags, tried in turn.
enum LocalPath {
    /// Time for one candidate beyond browsing: TCP, the handshake, and for a device the
    /// welcome. Bounds the whole search together with the browse window.
    static let attemptAllowance: Duration = .seconds(20)

    /// The first candidate for `tags` that `attempt` succeeds with. Discovery is only a hint,
    /// so a failed candidate is skipped, and one whose service has gone away meanwhile isn't
    /// tried. `fallback`, the last address the host was reached at, is tried next once
    /// `fallbackAfter` has passed (after the candidate under way, if any), or when browsing
    /// ends, whichever comes first; if that try fails while local network access is denied
    /// (the user has yet to answer the prompt), once more after access is granted or browsing
    /// ends. When nothing works, the last failure is thrown, or
    /// `.notFound` if there was no candidate at all. The whole search ends `allowance` after
    /// browsing does, however many candidates there are.
    static func first<T: Sendable>(
        tags: Set<String>, timeout: Duration, fallback: NWEndpoint? = nil, fallbackAfter: Duration = .seconds(2),
        allowance: Duration = attemptAllowance, held: (@Sendable () -> Bool)? = nil,
        _ attempt: @escaping @Sendable (NWEndpoint) async throws(ConnectionError) -> T
    ) async throws(ConnectionError) -> T {
        let window = BrowseWindow(timeout: timeout, held: held)
        return try await first(
            LocalBrowser.changes(tags: tags, window: window), window: window, fallback: fallback,
            fallbackAfter: fallbackAfter, allowance: allowance, attempt)
    }

    /// `first`, with the changes of a browse that ends with `window`.
    static func first<T: Sendable>(
        _ changes: AsyncThrowingStream<LocalBrowser.Change, any Error>, window: BrowseWindow,
        fallback: NWEndpoint?, fallbackAfter: Duration, allowance: Duration,
        _ attempt: @escaping @Sendable (NWEndpoint) async throws(ConnectionError) -> T
    ) async throws(ConnectionError) -> T {
        let work = Task { () -> Result<T, ConnectionError> in
            do throws(ConnectionError) {
                return .success(try await search(changes, window: window, fallback: fallback, fallbackAfter: fallbackAfter, attempt))
            } catch {
                return .failure(error)
            }
        }
        // Past the limit, the attempt under way is cancelled, which closes its connection.
        // The limit moves with the window (while the user answers the permission prompt).
        let timedOut = Mutex(false)
        let limit = Task {
            while true {
                let end = window.current.ends + allowance
                let now = ContinuousClock.now
                if now >= end { break }
                do { try await Task.sleep(until: min(end, now + .milliseconds(250))) } catch { return }
            }
            timedOut.withLock { $0 = true }
            work.cancel()
        }
        defer { limit.cancel() }
        let result = await withTaskCancellationHandler { await work.value } onCancel: { work.cancel() }
        if case .failure = result, timedOut.withLock({ $0 }) { throw .timeout("the Mac on the local network") }
        return try result.get()
    }

    /// What is left to try, kept up to date while a candidate is tried.
    private struct Queue {
        /// Found and not tried yet, in the order found.
        var pending: [NWEndpoint] = []
        var fallbackDue = false
        var browsing = true
        var browseFailure: ConnectionError?
        /// Local network access is denied for now (the permission prompt may be up).
        var denied = false
    }

    /// The queue, and a signal for each change to it.
    private final class Shared: Sendable {
        let queue = Mutex(Queue())
        let wake: AsyncStream<Void>
        private let wakeUp: AsyncStream<Void>.Continuation

        init() {
            (wake, wakeUp) = AsyncStream.makeStream(of: Void.self, bufferingPolicy: .bufferingNewest(1))
        }

        func update(_ change: (inout Queue) -> Void) {
            queue.withLock { change(&$0) }
            wakeUp.yield()
        }
    }

    private enum Next {
        case endpoint(NWEndpoint)
        case fallback(NWEndpoint)
        case wait
        case done(ConnectionError?)
    }

    private static func search<T>(
        _ changes: AsyncThrowingStream<LocalBrowser.Change, any Error>, window: BrowseWindow,
        fallback: NWEndpoint?, fallbackAfter: Duration, _ attempt: (NWEndpoint) async throws(ConnectionError) -> T
    ) async throws(ConnectionError) -> T {
        let shared = Shared()
        let access = Task {
            var denied = false
            while true {
                let now = window.current.denied
                if now != denied {
                    denied = now
                    shared.update { $0.denied = now }
                }
                do { try await Task.sleep(for: .milliseconds(250)) } catch { return }
            }
        }
        let browse = Task {
            do {
                for try await change in changes {
                    switch change {
                    case .added(let endpoint):
                        shared.update { if !$0.pending.contains(endpoint) { $0.pending.append(endpoint) } }
                    case .removed(let endpoint):
                        // Gone: a queued announcement of it is stale.
                        shared.update { $0.pending.removeAll { $0 == endpoint } }
                    }
                }
                shared.update { $0.browsing = false }
            } catch {
                let failure = error as? ConnectionError ?? .network(String(describing: error))
                shared.update {
                    $0.browsing = false
                    $0.browseFailure = failure
                }
            }
        }
        let timer = Task {
            do { try await Task.sleep(for: fallbackAfter) } catch { return }
            shared.update { $0.fallbackDue = true }
        }
        defer {
            browse.cancel()
            timer.cancel()
            access.cancel()
        }

        var fallback = fallback
        /// The fallback again, once: its first try failed while access was denied.
        var retry: NWEndpoint?
        var failure: ConnectionError?
        var wakes = shared.wake.makeAsyncIterator()
        while true {
            if Task.isCancelled { throw .closed }
            let denied = window.current.denied
            let next = shared.queue.withLock { q -> Next in
                if let f = fallback, q.fallbackDue || !q.browsing {
                    fallback = nil
                    return .fallback(f)
                }
                // The window says whether access is still denied; `q.denied`, which follows it,
                // only wakes the search when that changes.
                if let f = retry, !denied || !q.browsing {
                    retry = nil
                    return .endpoint(f)
                }
                if !q.pending.isEmpty { return .endpoint(q.pending.removeFirst()) }
                return q.browsing ? .wait : .done(q.browseFailure)
            }
            switch next {
            case .endpoint(let endpoint):
                do throws(ConnectionError) {
                    return try await attempt(endpoint)
                } catch {
                    if Task.isCancelled { throw .closed }
                    // The Mac itself said it removed this device, or that one side is too
                    // old: no other candidate can do better.
                    if error.settles { throw error }
                    failure = error
                }
            case .fallback(let endpoint):
                // Whether access was pending is noted before the try: the user may allow it
                // while the try is still failing.
                let pending = window.current.denied
                do throws(ConnectionError) {
                    return try await attempt(endpoint)
                } catch {
                    if Task.isCancelled { throw .closed }
                    // The Mac itself said it removed this device, or that one side is too
                    // old: no other candidate can do better.
                    if error.settles { throw error }
                    failure = error
                    // Tried while the user had yet to allow local network access: again once
                    // they have, or when browsing ends.
                    if pending || window.current.denied { retry = endpoint }
                }
            case .wait:
                // Ends early only when the task is cancelled.
                if await wakes.next() == nil { throw .closed }
            case .done(let browseFailure):
                throw failure ?? browseFailure ?? .notFound
            }
        }
    }
}
