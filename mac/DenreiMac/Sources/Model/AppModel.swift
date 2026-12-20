import AppKit
import DenreiControl
import Foundation
import Observation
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
        case failed(ControlError)
    }

    let supervisor: DaemonSupervisor
    let loginItem = LoginItem()
    let updater = Updater()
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
    /// `push_token` and pushes go to the daemon through one serial path, in order.
    private let relay: PushRelay
    /// What goes to the relay, kept in the order it happened.
    private let relayEvents: AsyncStream<RelayEvent>.Continuation

    /// Pushes yielded to the relay that it hasn't taken yet, held to the relay's limit too.
    private let pushesOnTheirWay = Counter()

    private final class Counter {
        var count = 0
    }

    private enum RelayEvent: Sendable {
        case token(PushRegistration)
        case push(JSONValue)
        case ready
        case lost
    }

    static let pollWhileOpen: Duration = .seconds(3)
    static let pollWhileClosed: Duration = .seconds(30)

    init(paths: DaemonPaths = .resolve()) {
        supervisor = DaemonSupervisor(paths: paths)
        let client = supervisor.client
        pairing = PairingModel(client: client)
        devices = DevicesModel(client: client)
        let log = log
        let (events, continuation) = AsyncStream<RelayEvent>.makeStream()
        relayEvents = continuation
        weak var weakSelf: AppModel?
        relay = PushRelay(
            sendToken: { r in await client.attemptPushToken(r) },
            sendPush: { p, peer throws(ControlError) in try await client.sendPush(p, to: peer) },
            onToken: { outcome in await MainActor.run { weakSelf?.tokenSent(outcome) } },
            note: { log.notice("\($0, privacy: .public)") })
        weakSelf = self
        let relay = relay
        let inFlight = pushesOnTheirWay
        Task {
            for await event in events {
                switch event {
                case .token(let r): await relay.setToken(r)
                case .push(let p):
                    inFlight.count -= 1
                    await relay.received(p)
                case .ready: await relay.daemonReady()
                case .lost: await relay.daemonLost()
                }
            }
        }
        supervisor.onReachable = { [weak self] in self?.daemonReachable() }
        supervisor.onUnreachable = { [weak self] in self?.relayEvents.yield(.lost) }
    }

    #if DEBUG
    /// Shows this state, with no daemon behind it (Demo.swift).
    func demo(
        _ state: DaemonSupervisor.State, version: String? = nil, status: DaemonStatus? = nil, sessions: [SessionInfo] = []
    ) {
        supervisor.demo(state, version: version)
        self.status = status
        connectedSessions = sessions
    }
    #endif

    var client: ControlClient { supervisor.client }
    var paths: DaemonPaths { supervisor.paths }

    // MARK: Lifecycle

    func launch() {
        supervisor.start()
        watchMenu()
        restartPolling()
        updater.start()
    }

    func shutdown() async {
        pollTask?.cancel()
        pairing.cancel()
        await supervisor.stop()
    }

    /// A daemon started answering: it hears the push registration again, as at every start,
    /// before the pushes that waited for it.
    private func daemonReachable() {
        relayEvents.yield(.ready)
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
        registration = .registered(token)
        sendPushToken()
    }

    func pushRegistrationFailed(_ error: any Error) {
        let e = error as NSError
        log.notice("remote notification registration failed: \(e.domain, privacy: .public) \(e.code)")
        registration = .failed(error.localizedDescription)
        sendPushToken()
    }

    /// The registration's outcome, for `push_token`. The relay sends the latest one to
    /// every daemon that starts.
    private func sendPushToken() {
        let token: Data?
        switch registration {
        case .pending: return
        case .registered(let t): token = t
        case .failed: token = nil
        }
        relayEvents.yield(
            .token(
                PushRegistration(
                    token: token, environment: BuildInfo.pushEnvironment, topic: BuildInfo.bundleID,
                    gateway: BuildInfo.gateway)))
    }

    private func tokenSent(_ outcome: PushRelay.TokenOutcome) {
        switch outcome {
        case .sent:
            log.info("sent push_token")
            tokenDelivery = .sent
        case .unsupported:
            log.notice("the daemon doesn't take push_token yet")
            tokenDelivery = .unsupported
        case .failed(let why):
            log.error("push_token failed: \(why.description, privacy: .public)")
            tokenDelivery = .failed(why)
        }
    }

    /// Hands a received push to the daemon as it came, in order with the others. Pushes
    /// wait while the daemon restarts (64 at most, for 10 minutes).
    func pushReceived(_ userInfo: [AnyHashable: Any]) {
        guard let payload = JSONValue(foundation: userInfo) else { return }
        guard pushesOnTheirWay.count < PushRelay.Limits().maxPushes else {
            log.notice("dropped a push: too many are on their way to the daemon")
            return
        }
        pushesOnTheirWay.count += 1
        relayEvents.yield(.push(payload))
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
                String(localized: "denrei \(v) is running")
            } else {
                String(localized: "denrei is running")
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
        case .up(let port?): lines.append(String(localized: "Local network: on (port \(String(port)))"))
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
        // Devices refused for their revisions: each too-old one by name, and once if this
        // Mac's app is too old for a device's.
        for o in status.outdated where o.tooOld == .device {
            lines.append(String(localized: "Update denrei on \(Self.short(o.device, limit: 40))"))
        }
        if status.outdated.contains(where: { $0.tooOld == .mac }) {
            lines.append(String(localized: "A newer iPhone app needs this Mac's app updated"))
        }
        // Plugins older than the daemon needs, as their latest hooks said.
        for plugin in status.outdatedPlugins {
            switch plugin {
            case .claude: lines.append(String(localized: "Update denrei's Claude Code plugin"))
            case .codex: lines.append(String(localized: "Update denrei's Codex plugin"))
            }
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
        if push == .off { return String(localized: "Local network only: no push notifications or internet path") }
        if case .failed = registration {
            return String(localized: "Push: unavailable in this build (local network only)")
        }
        switch tokenDelivery {
        case .unsupported:
            return String(localized: "Push: not supported by this daemon yet")
        case .failed(let why):
            return String(localized: "Push: \(Self.short(why.localizedDescription))")
        default:
            break
        }
        switch push {
        case .none: return String(localized: "Push: not set up")
        case .off: return String(localized: "Local network only: no push notifications or internet path")
        case .binding: return String(localized: "Push: setting up…")
        case .bound(let expires?):
            return String(localized: "Push: ready (until \(expires.formatted(date: .abbreviated, time: .omitted)))")
        case .bound(nil): return String(localized: "Push: ready")
        case .failed(let reason): return String(localized: "Push: failed (\(Self.short(DaemonText.shown(reason))))")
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
        Task { await CommandLineTool.install(helper: BuildInfo.helper) }
    }
}
