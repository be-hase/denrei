import AppKit
import Foundation
import Observation
import RCAControl
import os

/// The app's state: the daemon it runs, what the menu shows, and what it hands the daemon
/// (the APNs token and every received push). It holds no protocol logic.
@Observable final class AppModel {
    enum Registration: Equatable {
        case pending
        case registered(Data)
        case failed(String)
    }

    enum TokenDelivery: Equatable {
        case notSent
        case sent
        /// The daemon doesn't take the app's requests yet.
        case unsupported
        case failed(String)
    }

    let supervisor: DaemonSupervisor
    let loginItem = LoginItem()
    let pairing: PairingModel
    let devices: DevicesModel

    private(set) var status: DaemonStatus?
    /// The sessions that are rc on.
    private(set) var connectedSessions: [SessionInfo] = []
    /// Why the last status request failed.
    private(set) var statusError: String?
    private(set) var registration: Registration = .pending
    private(set) var tokenDelivery: TokenDelivery = .notSent

    private var menuOpen = false
    private var refreshes = 0
    private var pollTask: Task<Void, Never>?
    private var observers: [any NSObjectProtocol] = []
    private let log = Logger(subsystem: BuildInfo.bundleID, category: "app")

    static let pollWhileOpen: Duration = .seconds(3)
    static let pollWhileClosed: Duration = .seconds(30)

    init(paths: DaemonPaths = .resolve()) {
        supervisor = DaemonSupervisor(paths: paths)
        let client = supervisor.client
        pairing = PairingModel(client: client)
        devices = DevicesModel(client: client)
        supervisor.onReachable = { [weak self] in self?.daemonReachable() }
    }

    var client: ControlClient { supervisor.client }
    var paths: DaemonPaths { supervisor.paths }

    // MARK: Lifecycle

    func launch() {
        supervisor.start()
        watchMenu()
        restartPolling()
    }

    func shutdown() async {
        pollTask?.cancel()
        pairing.cancel()
        await supervisor.stop()
    }

    /// A daemon started answering: it hears the push registration again, as at every start.
    private func daemonReachable() {
        sendPushToken()
        Task { await refresh() }
        devices.daemonRestarted()
    }

    // MARK: Status polling

    /// The status bar menu opens and closes as an `NSMenu`; the app has no other menus.
    private func watchMenu() {
        let center = NotificationCenter.default
        observers.append(
            center.addObserver(forName: NSMenu.didBeginTrackingNotification, object: nil, queue: .main) {
                [weak self] _ in
                MainActor.assumeIsolated { self?.setMenuOpen(true) }
            })
        observers.append(
            center.addObserver(forName: NSMenu.didEndTrackingNotification, object: nil, queue: .main) {
                [weak self] _ in
                MainActor.assumeIsolated { self?.setMenuOpen(false) }
            })
    }

    private func setMenuOpen(_ open: Bool) {
        guard open != menuOpen else { return }
        menuOpen = open
        restartPolling()
        if open { loginItem.refresh() }
    }

    private func restartPolling() {
        pollTask?.cancel()
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                guard let self else { return }
                await self.refresh()
                try? await Task.sleep(for: self.menuOpen ? Self.pollWhileOpen : Self.pollWhileClosed)
            }
        }
    }

    func refresh() async {
        // Only the latest refresh publishes: an earlier one still waiting on the socket
        // may have asked a daemon that is gone.
        refreshes += 1
        let current = refreshes
        guard supervisor.isReachable else {
            status = nil
            connectedSessions = []
            statusError = nil
            return
        }
        do throws(ControlError) {
            let peer = try await client.ping()
            guard current == refreshes else { return }
            supervisor.observed(pid: peer.pid, version: peer.version)
            let next = try await client.status()
            let sessions = try await client.sessions().filter(\.rc)
            guard current == refreshes else { return }
            if next != status { log.debug("status: \(String(describing: next), privacy: .public)") }
            status = next
            connectedSessions = sessions
            statusError = nil
        } catch .notRunning {
            guard current == refreshes else { return }
            status = nil
            connectedSessions = []
            supervisor.lostDaemon()
        } catch {
            guard current == refreshes else { return }
            statusError = error.localizedDescription
        }
    }

    // MARK: Push

    func pushRegistered(_ token: Data) {
        log.info("registered for remote notifications")
        let changed = registration != .registered(token)
        registration = .registered(token)
        if changed || tokenDelivery != .sent { sendPushToken() }
    }

    func pushRegistrationFailed(_ error: any Error) {
        log.notice("remote notification registration failed: \(error.localizedDescription, privacy: .public)")
        registration = .failed(error.localizedDescription)
        sendPushToken()
    }

    /// `push_token`, once the registration's outcome is known and a daemon answers.
    private func sendPushToken() {
        guard supervisor.isReachable else { return }
        let token: Data?
        switch registration {
        case .pending: return
        case .registered(let t): token = t
        case .failed: token = nil
        }
        let reg = PushRegistration(
            token: token, environment: BuildInfo.pushEnvironment, topic: BuildInfo.bundleID,
            gateway: BuildInfo.gateway)
        Task {
            do throws(ControlError) {
                try await client.sendPushToken(reg)
                tokenDelivery = .sent
                log.info("sent push_token")
            } catch .unsupported {
                log.notice("the daemon doesn't take push_token yet")
                tokenDelivery = .unsupported
            } catch {
                log.error("push_token failed: \(error.localizedDescription, privacy: .public)")
                tokenDelivery = .failed(error.localizedDescription)
            }
        }
    }

    /// Hands a received push to the daemon as it came. A daemon that is restarting gets a
    /// few seconds to come back.
    func pushReceived(_ userInfo: [AnyHashable: Any]) {
        guard let payload = JSONValue(foundation: userInfo) else { return }
        Task {
            for attempt in 0..<4 {
                if attempt > 0 { try? await Task.sleep(for: .seconds(1)) }
                do throws(ControlError) {
                    try await client.sendPush(payload)
                    return
                } catch .notRunning, .closed, .timedOut, .unsupported {
                    // A daemon that ends during the request looks like one without the
                    // app's requests: both get the retries.
                    continue
                } catch {
                    log.error("push failed: \(error.localizedDescription, privacy: .public)")
                    return
                }
            }
            log.error("no daemon took a push (an older daemon doesn't take them); dropped it")
        }
    }

    // MARK: Menu text

    var menuBarSymbol: String {
        switch supervisor.state {
        case .running, .external: "iphone.radiowaves.left.and.right"
        case .failed, .notBundled: "exclamationmark.triangle"
        default: "iphone"
        }
    }

    var daemonLine: String {
        switch supervisor.state {
        case .stopped: String(localized: "The daemon is stopped")
        case .starting: String(localized: "Starting the daemon…")
        case .running:
            if let v = supervisor.version {
                String(localized: "rca \(v) is running")
            } else {
                String(localized: "rca is running")
            }
        case .external: String(localized: "Using a daemon started elsewhere")
        case .restarting(_, let reason):
            String(localized: "The daemon stopped (\(Self.short(reason))); restarting…")
        case .failed(let reason):
            String(localized: "The daemon keeps stopping: \(Self.short(reason))")
        case .notBundled: String(localized: "This build has no bundled daemon")
        }
    }

    var canRetry: Bool {
        if case .failed = supervisor.state { true } else { false }
    }

    var detailLines: [String] {
        guard supervisor.isReachable else { return [] }
        if let statusError { return [String(localized: "No answer: \(Self.short(statusError))")] }
        guard let status else { return [] }
        var lines: [String] = []
        switch status.localPath {
        case .up(let port?): lines.append(String(localized: "Local network: on (port \(port))"))
        case .up(nil): lines.append(String(localized: "Local network: on"))
        case .down: lines.append(String(localized: "Local network: off"))
        case .unknown: break
        }
        if let n = status.devices {
            lines.append(
                n == 0
                    ? String(localized: "No paired devices")
                    : String(localized: "Paired devices: \(n)"))
        }
        if status.pairingOpen == true {
            lines.append(String(localized: "A pairing is open"))
        }
        lines.append(pushLine(status.push))
        return lines
    }

    /// The rc-on sessions, a few at most.
    var sessionLines: [String] {
        guard supervisor.isReachable, statusError == nil else { return [] }
        let shown = connectedSessions.prefix(8).map { s in
            String(localized: "\(Self.short(s.title, limit: 40)) (\(s.agent))")
        }
        let more = connectedSessions.count - shown.count
        return more > 0 ? shown + [String(localized: "and \(more) more")] : shown
    }

    private func pushLine(_ push: DaemonStatus.Push) -> String {
        if case .failed = registration {
            return String(localized: "Push: unavailable in this build (local network only)")
        }
        switch tokenDelivery {
        case .unsupported:
            return String(localized: "Push: not supported by this daemon yet")
        case .failed(let why):
            return String(localized: "Push: \(Self.short(why))")
        default:
            break
        }
        switch push {
        case .none: return String(localized: "Push: not set up")
        case .binding: return String(localized: "Push: setting up…")
        case .bound(let expires?):
            return String(localized: "Push: ready (until \(expires.formatted(date: .abbreviated, time: .omitted)))")
        case .bound(nil): return String(localized: "Push: ready")
        case .failed(let reason): return String(localized: "Push: failed (\(Self.short(reason)))")
        case .unknown:
            return registration == .pending
                ? String(localized: "Push: registering…") : String(localized: "Push: registered")
        }
    }

    static func short(_ text: String, limit: Int = 80) -> String {
        let line = text.split(whereSeparator: \.isNewline).first.map(String.init) ?? text
        return line.count > limit ? String(line.prefix(limit - 1)) + "…" : line
    }

    // MARK: Actions

    func openLogs() {
        try? FileManager.default.createDirectory(at: paths.logs, withIntermediateDirectories: true)
        NSWorkspace.shared.open(paths.logs)
    }

    func installCommandLineTool() {
        CommandLineTool.install(helper: BuildInfo.helper)
    }
}
