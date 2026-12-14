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

    /// The `_rca._tcp` services whose instance name is one of `tags`, as they appear, for up
    /// to `timeout`. A service that goes away and comes back is yielded again. Stopping the
    /// iteration stops browsing. Throws `ConnectionError.network` if the app may not use the
    /// local network: only after `permissionWait`, since the first browse asks the user.
    public static func candidates(tags: Set<String>, timeout: Duration) -> AsyncThrowingStream<NWEndpoint, any Error> {
        let (stream, continuation) = AsyncThrowingStream.makeStream(of: NWEndpoint.self)
        let wanted = Set(tags.map { $0.lowercased() })
        let browser = NWBrowser(for: .bonjour(type: LocalTags.serviceType, domain: nil), using: NWParameters())
        struct State {
            /// The matching services present now.
            var present = Set<NWEndpoint>()
            var denied = false
        }
        let state = Mutex(State())
        browser.browseResultsChangedHandler = { results, _ in
            let matching = Set(results.compactMap { result -> NWEndpoint? in
                guard case .service(let name, _, _, _) = result.endpoint, wanted.contains(name.lowercased())
                else { return nil }
                return result.endpoint
            })
            let added = state.withLock { s in
                defer { s.present = matching }
                return matching.subtracting(s.present)
            }
            for endpoint in added { continuation.yield(endpoint) }
        }
        browser.stateUpdateHandler = { browserState in
            switch browserState {
            case .ready:
                state.withLock { $0.denied = false }
            case .waiting(let error):
                // Denied for now, or no network yet: either may pass before the time is up.
                state.withLock { $0.denied = isDenied(error) }
            case .failed(let error):
                continuation.finish(throwing: ConnectionError.network(
                    isDenied(error) ? deniedMessage : error.localizedDescription))
            default:
                break
            }
        }
        let timer = Task {
            do { try await Task.sleep(for: timeout) } catch { return }
            // Give the user time to answer the permission prompt.
            let giveUp = ContinuousClock.now + permissionWait
            while state.withLock({ $0.denied }), ContinuousClock.now < giveUp {
                do { try await Task.sleep(for: .milliseconds(250)) } catch { return }
            }
            if state.withLock({ $0.denied }) {
                continuation.finish(throwing: ConnectionError.network(deniedMessage))
            } else {
                continuation.finish()
            }
        }
        continuation.onTermination = { _ in
            timer.cancel()
            browser.cancel()
        }
        browser.start(queue: DispatchQueue(label: "rca.browse"))
        return stream
    }

    static let deniedMessage = "local network access is off for this app"

    private static func isDenied(_ error: NWError) -> Bool {
        if case .dns(let code) = error { code == policyDenied } else { false }
    }
}

/// Connecting over the local path: the candidates found for a set of tags, tried in turn.
enum LocalPath {
    /// Time for one candidate beyond browsing: TCP, the handshake, and for a device the
    /// welcome. Bounds the whole search together with the browse timeout.
    static let attemptAllowance: Duration = .seconds(20)

    /// The first candidate for `tags` that `attempt` succeeds with. Discovery is only a hint,
    /// so a failed candidate is skipped. `fallback`, the last address the host was reached
    /// at, is tried when no tag has shown up after `fallbackAfter`, or when browsing ends
    /// without success. When nothing works, the last failure is thrown, or `.notFound` if
    /// there was no candidate at all. The whole search ends after `timeout` plus
    /// `allowance`, however many candidates there are.
    static func first<T: Sendable>(
        tags: Set<String>, timeout: Duration, fallback: NWEndpoint? = nil, fallbackAfter: Duration = .seconds(2),
        allowance: Duration = attemptAllowance,
        _ attempt: @escaping @Sendable (NWEndpoint) async throws(ConnectionError) -> T
    ) async throws(ConnectionError) -> T {
        let work = Task { () -> Result<T, ConnectionError> in
            do throws(ConnectionError) {
                return .success(try await search(
                    tags: tags, timeout: timeout, fallback: fallback, fallbackAfter: fallbackAfter, attempt))
            } catch {
                return .failure(error)
            }
        }
        // Past the limit, the attempt under way is cancelled, which closes its connection.
        let timedOut = Mutex(false)
        let limit = Task {
            do { try await Task.sleep(for: timeout + allowance) } catch { return }
            timedOut.withLock { $0 = true }
            work.cancel()
        }
        defer { limit.cancel() }
        let result = await withTaskCancellationHandler { await work.value } onCancel: { work.cancel() }
        if case .failure = result, timedOut.withLock({ $0 }) { throw .timeout("the Mac on the local network") }
        return try result.get()
    }

    private static func search<T>(
        tags: Set<String>, timeout: Duration, fallback: NWEndpoint?, fallbackAfter: Duration,
        _ attempt: (NWEndpoint) async throws(ConnectionError) -> T
    ) async throws(ConnectionError) -> T {
        var failure: ConnectionError?
        var triedFallback = false
        func tryEndpoint(_ endpoint: NWEndpoint) async throws(ConnectionError) -> T? {
            do throws(ConnectionError) {
                return try await attempt(endpoint)
            } catch {
                if Task.isCancelled { throw .closed }
                failure = error
                return nil
            }
        }
        var sawTag = false
        do {
            // The fallback goes into the same stream, so it is tried while browsing goes on.
            for try await found in merged(LocalBrowser.candidates(tags: tags, timeout: timeout),
                                          fallback: fallback, after: fallbackAfter) {
                switch found {
                case .tag(let endpoint):
                    sawTag = true
                    if let session = try await tryEndpoint(endpoint) { return session }
                case .fallback(let endpoint):
                    // A tag showed up meanwhile: the fallback waits for the end of browsing.
                    guard !sawTag else { continue }
                    triedFallback = true
                    if let session = try await tryEndpoint(endpoint) { return session }
                }
            }
        } catch let error as ConnectionError {
            failure = failure ?? error
        } catch {
            failure = failure ?? .network(String(describing: error))
        }
        if Task.isCancelled { throw .closed }
        if let fallback, !triedFallback, let session = try await tryEndpoint(fallback) { return session }
        throw failure ?? .notFound
    }

    private enum Found: Sendable {
        case tag(NWEndpoint)
        case fallback(NWEndpoint)
    }

    /// `candidates`, with `fallback` added after `after`.
    private static func merged(
        _ candidates: AsyncThrowingStream<NWEndpoint, any Error>, fallback: NWEndpoint?, after: Duration
    ) -> AsyncThrowingStream<Found, any Error> {
        let (stream, continuation) = AsyncThrowingStream.makeStream(of: Found.self)
        let browse = Task {
            do {
                for try await endpoint in candidates { continuation.yield(.tag(endpoint)) }
                continuation.finish()
            } catch {
                continuation.finish(throwing: error)
            }
        }
        let timer = Task {
            guard let fallback else { return }
            do { try await Task.sleep(for: after) } catch { return }
            continuation.yield(.fallback(fallback))
        }
        continuation.onTermination = { _ in
            browse.cancel()
            timer.cancel()
        }
        return stream
    }
}
