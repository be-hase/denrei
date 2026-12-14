import Foundation
import RCAKit

/// The live connection to one paired Mac: connects while the app is in the foreground,
/// keeps the sessions, and sends commands.
@MainActor
@Observable
final class HostConnection: Identifiable {
    enum State: Equatable {
        case offline
        case connecting
        case online
        /// Waiting to try again, with the reason.
        case failed(String)
        /// The relay no longer accepts this device.
        case revoked
    }

    nonisolated let id: String
    private(set) var host: PairedHost
    private(set) var state: State = .offline
    private(set) var sessions: [String: SessionModel] = [:]
    private(set) var hostName: String

    private let keys: DeviceKeys
    private var session: ChannelSession?
    private var loop: Task<Void, Never>?
    private var pending: [String: CheckedContinuation<CommandResult, any Error>] = [:]
    private var hostCursor: Int64?
    private var wanted = false

    init(host: PairedHost, keys: DeviceKeys) {
        id = host.id.text
        self.host = host
        self.keys = keys
        hostName = host.name
    }

    /// Sessions in display order: most recent first within each section.
    func sessions(in section: SessionSection) -> [SessionModel] {
        sessions.values
            .filter { $0.summary.section == section }
            .sorted { $0.lastActivity > $1.lastActivity }
    }

    var needsAttention: Int {
        sessions.values.count { $0.summary.section == .needsYou }
    }

    // MARK: Lifecycle

    /// Connects, and reconnects with backoff until `stop()`.
    func start() {
        wanted = true
        guard loop == nil else { return }
        loop = Task { await run() }
    }

    /// Closes the connection (the app went to the background, or the host was removed).
    func stop() {
        wanted = false
        loop?.cancel()
        loop = nil
        if let session { Task { await session.close() } }
        session = nil
        failPending(ConnectionError.closed)
        if state != .revoked { state = .offline }
    }

    private func run() async {
        var delay: Duration = .seconds(1)
        while wanted, !Task.isCancelled {
            state = .connecting
            do {
                try await connectOnce()
                delay = .seconds(1)
            } catch let error as ConnectionError {
                if error == .closed || Task.isCancelled { break }
                if error.isUnauthorized {
                    state = .revoked
                    Log.shared.add("host \(id.prefix(6)): this device is not paired any more")
                    break
                }
                state = .failed(error.description)
                Log.shared.add("host \(id.prefix(6)): \(error.description)")
            } catch {
                state = .failed(String(describing: error))
            }
            failPending(ConnectionError.closed)
            session = nil
            guard wanted, !Task.isCancelled else { break }
            try? await Task.sleep(for: delay)
            delay = min(delay * 2, .seconds(30))
        }
        if state == .connecting || state == .online { state = .offline }
        loop = nil
    }

    private func connectOnce() async throws {
        let session = try await ChannelSession.connect(to: host, keys: keys)
        self.session = session
        defer { Task { await session.close() } }
        let resume = Hello.Resume(host: hostCursor, sessions: sessions.mapValues(\.lastSeq).filter { $0.value > 0 })
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0"
        let build = Int(Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "")
        try await session.send(Hello(app: .init(version: version, build: build), resume: resume, history: 300))
        Log.shared.add("host \(id.prefix(6)): connected")
        for try await data in session.messages {
            handle(data)
        }
        throw await session.closeReason ?? ConnectionError.closed
    }

    private func handle(_ data: Data) {
        let message: ServerMessage
        do {
            message = try ServerMessage(json: data)
        } catch {
            Log.shared.add("host \(id.prefix(6)): undecodable message")
            return
        }
        switch message {
        case .welcome(let w):
            state = .online
            hostName = w.host.name
            if host.name != w.host.name { host.name = w.host.name }
            let open = Set(w.sessions.map(\.id))
            for s in w.sessions {
                if let model = sessions[s.id] {
                    model.summary = s
                } else {
                    sessions[s.id] = SessionModel(summary: s)
                }
            }
            // Sessions the Mac no longer has.
            for id in sessions.keys where !open.contains(id) {
                sessions[id] = nil
            }
            for (sid, reason) in w.gaps {
                sessions[sid]?.noteGap(reason)
            }
        case .event(let e):
            if e.s.isEmpty {
                hostCursor = max(hostCursor ?? 0, e.seq)
                return
            }
            if case .sessionUpdated(let s) = e.body, sessions[e.s] == nil {
                sessions[e.s] = SessionModel(summary: s)
            }
            sessions[e.s]?.apply(e)
        case .result(let r):
            if let id = r.id, let waiter = pending.removeValue(forKey: id) {
                waiter.resume(returning: r)
            }
        case .unknown:
            break
        }
    }

    // MARK: Commands

    struct CommandFailed: Error, CustomStringConvertible {
        var code: String?
        var message: String?
        var description: String { message ?? code ?? String(localized: "The Mac refused the command") }
    }

    /// Sends a command and waits for its result; throws when it fails or the connection ends.
    @discardableResult
    func send(_ op: Command.Op) async throws -> CommandResult {
        guard let session, state == .online else { throw ConnectionError.hostOffline }
        let command = Command(op)
        let id = command.id ?? command.commandID
        let result = try await withCheckedThrowingContinuation { (c: CheckedContinuation<CommandResult, any Error>) in
            pending[id] = c
            Task {
                do {
                    try await session.send(command)
                } catch {
                    self.pending.removeValue(forKey: id)?.resume(throwing: error)
                }
            }
        }
        guard result.ok else { throw CommandFailed(code: result.code, message: result.message) }
        return result
    }

    private func failPending(_ error: any Error) {
        let waiters = pending
        pending.removeAll()
        for (_, w) in waiters { w.resume(throwing: error) }
    }
}
