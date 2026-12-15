import Foundation
import Network
import Synchronization

/// Choosing a path (docs/spec/04-transport.md#choosing-a-path): browse first; if no local
/// candidate shows up within a moment, or a local candidate fails, start the internet path as
/// well, and keep browsing. Both stay eligible until one has finished: the first to finish
/// wins, and the other is cancelled (a result it still produces is discarded).
enum PathChoice {
    /// What the local search reports, which decides when the internet path starts.
    final class LocalSearch: Sendable {
        fileprivate let events: Inbox<Event>
        fileprivate let internet = Mutex(false)

        fileprivate init(_ events: Inbox<Event>) {
            self.events = events
        }

        /// A local candidate is being tried.
        func found() { events.append(.found) }
        /// A local candidate failed.
        func failed() { events.append(.failed) }
        /// Whether the internet path is trying: browsing goes on meanwhile, so that both
        /// paths stay eligible until one has finished.
        var internetTrying: Bool { internet.withLock { $0 } }
    }

    fileprivate enum Event: Sendable {
        case found
        case failed
        case startInternet
        case ended(isLocal: Bool, ConnectionError)
        case won(isLocal: Bool)
    }

    /// The first result, claimed by whoever finishes first.
    private final class Winner<T: Sendable>: Sendable {
        private let state = Mutex<(claimed: Bool, value: T?)>((false, nil))

        /// Keeps `value` if nobody has finished before; false otherwise.
        func claim(_ value: T) -> Bool {
            state.withLock { s in
                guard !s.claimed else { return false }
                s = (true, value)
                return true
            }
        }

        func take() -> T? { state.withLock { $0.value.take() } }
    }

    /// Runs `local` at once and `internet` (if there is one) once `internetAfter` has passed
    /// without a local candidate, or once a local candidate or the whole local search fails.
    /// The first to succeed wins; the other is cancelled, and a result it still returns is
    /// handed to `discard`. When both fail, the more telling failure is thrown: the internet
    /// path's, unless the local one did more than find nothing.
    static func first<T: Sendable>(
        internetAfter: Duration,
        local: @escaping @Sendable (LocalSearch) async throws(ConnectionError) -> T,
        internet: (@Sendable () async throws(ConnectionError) -> T)?,
        discard: @escaping @Sendable (T) async -> Void
    ) async throws(ConnectionError) -> (T, isLocal: Bool) {
        let events = Inbox<Event>()
        let winner = Winner<T>()
        func run(isLocal: Bool, _ body: @escaping @Sendable () async throws(ConnectionError) -> T) -> Task<Void, Never> {
            Task {
                do throws(ConnectionError) {
                    let value = try await body()
                    if winner.claim(value) {
                        events.append(.won(isLocal: isLocal))
                    } else {
                        await discard(value)
                    }
                } catch {
                    events.append(.ended(isLocal: isLocal, error))
                }
            }
        }
        let search = LocalSearch(events)
        let localTask = run(isLocal: true) { () throws(ConnectionError) -> T in try await local(search) }
        var internetTask: Task<Void, Never>?
        let timer = Task {
            do { try await Task.sleep(for: internetAfter) } catch { return }
            events.append(.startInternet)
        }
        defer {
            timer.cancel()
            localTask.cancel()
            internetTask?.cancel()
        }
        var found = false
        var localError: ConnectionError?
        var internetError: ConnectionError?
        func startInternet() {
            guard internetTask == nil, let internet else { return }
            search.internet.withLock { $0 = true }
            internetTask = run(isLocal: false, internet)
        }
        let result: (T, Bool)? = await withTaskCancellationHandler {
            while true {
                guard let event = try? await events.next() else { return nil }
                switch event {
                case .found: found = true
                case .failed: startInternet()
                case .startInternet: if !found { startInternet() }
                case .won(let isLocal):
                    guard let value = winner.take() else { return nil }
                    return (value, isLocal)
                case .ended(let isLocal, let error):
                    if isLocal {
                        localError = error
                        startInternet()
                    } else {
                        internetError = error
                        search.internet.withLock { $0 = false }
                    }
                    if localError != nil, internetTask == nil || internetError != nil { return nil }
                }
            }
        } onCancel: {
            events.finish(.closed)
        }
        if let result { return result }
        if Task.isCancelled { throw .closed }
        throw best(local: localError, internet: internetError)
    }

    /// The failure to report: the internet path's, unless the local one is more than not
    /// finding the Mac.
    static func best(local: ConnectionError?, internet: ConnectionError?) -> ConnectionError {
        guard let internet else { return local ?? .notFound }
        switch local {
        case nil, .notFound?, .timeout?: return internet
        default: return internet == .noAnswer || internet == .closed ? local! : internet
        }
    }
}

extension ChannelSession {
    /// How long the local path has before the internet path starts too, when no local
    /// candidate has shown up.
    public static let internetAfter: Duration = .seconds(1)

    /// Connects to a paired host on whichever path finishes its handshake first
    /// (docs/spec/04-transport.md#choosing-a-path): the local network as in
    /// `connect(to:keys:hello:browsing:)`, and, through `internet` when the host has given
    /// this device a push address, the internet path once no local candidate has shown up
    /// within `internetAfter` or one has failed. Browsing goes on while the internet path
    /// tries. The other path closes before it sends `hello`; the winner then sends `hello`
    /// and waits for `welcome`. `reply` is this device's push address for the host while the
    /// host hasn't acknowledged it.
    public static func connect(
        to host: PairedHost, keys: DeviceKeys, hello: Hello, internet: InternetPath?, reply: Signed? = nil,
        browsing timeout: Duration = browseTimeout, internetAfter: Duration = internetAfter,
        progress: @escaping @Sendable (InternetProgress) -> Void = { _ in }
    ) async throws(ConnectionError) -> Connected {
        let fallback = host.lastAddress.flatMap { NWEndpoint(hostPort: $0) }
        let reachable = internet != nil && host.usableHostPush(device: keys.signer.publicKey) != nil
        let canBrowse = host.discoveryKey != nil || fallback != nil
        let internetPath: (@Sendable () async throws(ConnectionError) -> Opened)? = if let internet, reachable {
            { () throws(ConnectionError) -> Opened in
                try await internet.handshake(to: host, keys: keys, reply: reply, progress: progress)
            }
        } else {
            nil
        }
        guard canBrowse || internetPath != nil else {
            throw .unexpected("this Mac can't be found on the local network until it is paired again")
        }
        let (opened, _) = try await PathChoice.first(
            internetAfter: internetAfter,
            local: { search throws(ConnectionError) -> Opened in
                guard canBrowse else { throw .notFound }
                return try await LocalPath.first(
                    tags: Set(host.discoveryTags), timeout: timeout, fallback: fallback,
                    held: { search.internetTrying }
                ) { endpoint throws(ConnectionError) in
                    if case .service = endpoint { search.found() }
                    do throws(ConnectionError) {
                        let transport = try await TCPTransport.connect(to: endpoint)
                        return try await handshake(to: host, keys: keys, over: transport, path: .local)
                    } catch {
                        search.failed()
                        throw error
                    }
                }
            },
            internet: internetPath,
            discard: { await $0.session.close() })
        return try await welcome(opened, hello: hello)
    }
}
