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

        /// The value, if one was kept; nothing can be kept after this.
        func take() -> T? {
            state.withLock { s in
                s.claimed = true
                return s.value.take()
            }
        }
    }

    /// Runs `local` at once and `internet` (if there is one) once `internetAfter` has passed
    /// without a local candidate, or once a local candidate or the whole local search fails.
    /// The first to succeed wins; the other is cancelled, and a result it still returns is
    /// handed to `discard`. When both fail, the more telling failure is thrown: the internet
    /// path's, unless the local one did more than find nothing.
    static func first<T: Sendable>(
        internetAfter: Duration, throughHub: Bool = false,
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
        /// A failure that settles it whatever the other path does: the Mac removed this device,
        /// or said that one side is too old.
        var final: ConnectionError?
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
                    if error.settles {
                        final = error
                        return nil
                    }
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
        if let final {
            if let value = winner.take() { await discard(value) }
            throw final
        }
        if Task.isCancelled {
            // A candidate that finished as the wait was given up: nobody takes it.
            if let value = winner.take() { await discard(value) }
            throw .closed
        }
        throw best(local: localError, internet: internetError, throughHub: throughHub)
    }

    /// The failure to report: the internet path's, unless the local one is more than not
    /// finding the Mac. Through a hub, the internet path's: away from its network, the Mac
    /// is reached through the hub only, and the hub's failure says why it wasn't.
    static func best(local: ConnectionError?, internet: ConnectionError?, throughHub: Bool = false) -> ConnectionError {
        guard let internet else { return local ?? .notFound }
        // Ended because the link no longer stands: the hub's is no answer at all.
        if internet == .hubUnlinked { return local ?? internet }
        if throughHub, internet != .closed { return internet }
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
    /// this device a grant for the relay, the internet path once no local candidate has shown
    /// up within `internetAfter` or one has failed. Browsing goes on while the internet path
    /// tries. The other path closes before it sends `hello`; the winner then sends `hello`
    /// and waits for `welcome`.
    public static func connect(
        to host: PairedHost, keys: DeviceKeys, hello: Hello, internet: InternetPath?,
        browsing timeout: Duration = browseTimeout, internetAfter: Duration = internetAfter,
        progress: @escaping @Sendable (InternetProgress) -> Void = { _ in }
    ) async throws(ConnectionError) -> Connected {
        let reconnection = try await reconnect(
            to: host, keys: keys, hello: hello, internet: internet, kept: nil, browsing: timeout,
            internetAfter: internetAfter, progress: progress)
        guard case .connected(let connected) = reconnection else { throw .unexpected("resumed no channel") }
        return connected
    }

    /// As `connect(to:keys:hello:internet:...)`, but a candidate transport on either path
    /// first tries to resume `kept`, a channel whose transport was lost
    /// (docs/spec/06-security.md#channel-resumption): the first resumption to switch wins,
    /// and `kept` goes on without `hello`. Once the host refuses it, `kept` has ended, and
    /// candidates run the device handshake. A kept channel that isn't resumed this time
    /// stays kept, unless it ended.
    ///
    /// With `hub` (`HubLink.hub(for:among:)`), the internet path goes through the hub to
    /// `host` (docs/spec/04-transport.md#through-a-hub): the offer is the hub's, the channel
    /// `host`'s, and no offer goes once `linked` says the link no longer stands. A hub
    /// without a usable grant or an enrollment is as a Mac without them: no internet path.
    public static func reconnect(
        to host: PairedHost, via hub: PairedHost? = nil, linked: HubLink.Check? = nil, keys: DeviceKeys, hello: Hello, internet: InternetPath?,
        kept: ChannelSession?, browsing timeout: Duration = browseTimeout, internetAfter: Duration = internetAfter,
        progress: @escaping @Sendable (InternetProgress) -> Void = { _ in }
    ) async throws(ConnectionError) -> Reconnection {
        let kept = await Kept(kept)
        let fallback = host.lastAddress.flatMap { NWEndpoint(hostPort: $0) }
        // The offer is a sealed message, which names the enrollment: a host stored without
        // one is reached on the local network until a `welcome` gives it. Through a hub, the
        // offer is the hub's, and goes to the host's address on the hub's network.
        let signaled = hub ?? host
        let reachable = internet != nil && signaled.usableGrant(device: keys.signer.publicKey) != nil
            && signaled.enrollment != nil
            && (hub.map { HubLink.forward(to: host, via: $0) != nil } ?? true)
        let canBrowse = host.discoveryKey != nil || fallback != nil
        let internetPath: (@Sendable () async throws(ConnectionError) -> Established)? = if let internet, reachable {
            { () throws(ConnectionError) -> Established in
                try await internet.establish(
                    to: host, via: hub, linked: linked, keys: keys, kept: kept, progress: progress)
            }
        } else {
            nil
        }
        guard canBrowse || internetPath != nil else {
            throw .unexpected(ConnectionError.Reason.pairAgain)
        }
        let (established, _) = try await PathChoice.first(
            internetAfter: internetAfter, throughHub: internetPath != nil && hub != nil,
            local: { search throws(ConnectionError) -> Established in
                guard canBrowse else { throw .notFound }
                return try await LocalPath.first(
                    tags: Set(host.discoveryTags), timeout: timeout, fallback: fallback,
                    held: { search.internetTrying }
                ) { endpoint throws(ConnectionError) in
                    if case .service = endpoint { search.found() }
                    do throws(ConnectionError) {
                        let transport = try await TCPTransport.connect(to: endpoint)
                        return try await establish(to: host, keys: keys, over: transport, path: .local, kept: kept)
                    } catch {
                        // The Mac's own word settles it: the internet path can't do better.
                        if !error.settles { search.failed() }
                        throw error
                    }
                }
            },
            internet: internetPath,
            discard: { await $0.discard() })
        switch established {
        case .opened(let opened): return .connected(try await welcome(opened, hello: hello, enrollment: host.enrollment))
        case .resumed(let moved): return .resumed(moved)
        }
    }

    /// Moves `session`, on the internet path, to the local network once the host shows up
    /// there (docs/spec/04-transport.md#connection-lifecycle-device): looks for the host's
    /// discovery tags for `browsing`, and resumes the channel on the first candidate that
    /// answers. Until R3 the internet transport carries the channel. Throws `.notFound` when
    /// no candidate showed up; a refusal ends the channel, as any refused resumption does.
    public static func moveToLocal(
        _ session: ChannelSession, host: PairedHost, browsing timeout: Duration = browseTimeout
    ) async throws(ConnectionError) -> Moved {
        guard host.discoveryKey != nil else { throw .notFound }
        guard let kept = await Kept(session, attached: true) else { throw .closed }
        return try await LocalPath.first(tags: Set(host.discoveryTags), timeout: timeout) {
            endpoint throws(ConnectionError) in
            let transport = try await TCPTransport.connect(to: endpoint)
            switch try await session.move(over: transport, epoch: kept.epoch) {
            case .moved(let link):
                return Moved(session: session, address: transport.remoteAddress, path: .local, link: link)
            case .refused(let why):
                transport.close(.closed)
                throw .channel(.aborted(why))
            }
        }
    }
}
