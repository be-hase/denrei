import Foundation
import Network
import Synchronization

/// Finds the daemon on the local network with Bonjour (docs/spec/04-transport.md#discovery).
public enum LocalBrowser {
    /// The mDNS responder refused to browse: the app has no local network access.
    static let policyDenied: Int32 = -65570  // kDNSServiceErr_PolicyDenied

    /// The `_rca._tcp` services whose instance name is one of `tags`, each once, as they
    /// appear, for up to `timeout`. Stopping the iteration stops browsing. Throws
    /// `ConnectionError.network` if the app may not use the local network.
    public static func candidates(tags: Set<String>, timeout: Duration) -> AsyncThrowingStream<NWEndpoint, any Error> {
        let (stream, continuation) = AsyncThrowingStream.makeStream(of: NWEndpoint.self)
        let wanted = Set(tags.map { $0.lowercased() })
        let browser = NWBrowser(for: .bonjour(type: LocalTags.serviceType, domain: nil), using: NWParameters())
        let seen = Mutex(Set<NWEndpoint>())
        browser.browseResultsChangedHandler = { results, _ in
            for result in results {
                guard case .service(let name, _, _, _) = result.endpoint, wanted.contains(name.lowercased()),
                      seen.withLock({ $0.insert(result.endpoint).inserted })
                else { continue }
                continuation.yield(result.endpoint)
            }
        }
        browser.stateUpdateHandler = { state in
            switch state {
            case .failed(let error):
                continuation.finish(throwing: ConnectionError.network(denied(error) ?? error.localizedDescription))
            case .waiting(let error):
                // Other reasons to wait (no network yet) may pass before the timeout.
                if let why = denied(error) { continuation.finish(throwing: ConnectionError.network(why)) }
            default:
                break
            }
        }
        let timer = Task {
            try? await Task.sleep(for: timeout)
            continuation.finish()
        }
        continuation.onTermination = { _ in
            timer.cancel()
            browser.cancel()
        }
        browser.start(queue: DispatchQueue(label: "rca.browse"))
        return stream
    }

    private static func denied(_ error: NWError) -> String? {
        guard case .dns(let code) = error, code == policyDenied else { return nil }
        return "local network access is off for this app"
    }
}

/// Connecting over the local path: the candidates found for a set of tags, tried in turn.
enum LocalPath {
    /// The first candidate for `tags` that `attempt` succeeds with. Discovery is only a hint,
    /// so a failed candidate is skipped; when none works, the last failure is thrown, or
    /// `.notFound` if no candidate appeared within `timeout`.
    static func first<T>(
        tags: Set<String>, timeout: Duration, _ attempt: (NWEndpoint) async throws(ConnectionError) -> T
    ) async throws(ConnectionError) -> T {
        var failure: ConnectionError?
        do {
            for try await endpoint in LocalBrowser.candidates(tags: tags, timeout: timeout) {
                do throws(ConnectionError) {
                    return try await attempt(endpoint)
                } catch .closed {
                    throw ConnectionError.closed  // cancelled
                } catch {
                    failure = error
                }
            }
        } catch let error as ConnectionError {
            throw error
        } catch {
            throw .network(String(describing: error))
        }
        if Task.isCancelled { throw .closed }
        throw failure ?? .notFound
    }
}
