import AppKit
import DenreiControl
import Foundation
import Observation
import os

/// The app's state: the daemon it runs, and what the menu shows. It holds no protocol
/// logic.
@Observable final class AppModel {
    let supervisor: DaemonSupervisor
    let loginItem = LoginItem()
    let updater = Updater()
    let pairing: PairingModel
    let devices: DevicesModel

    private(set) var status: DaemonStatus?
    /// The conversations devices started or resumed that the daemon runs.
    private(set) var deviceConversations: [DeviceConversation] = []
    /// Why the last status request failed.
    private(set) var statusError: String?

    private let continued = ContinuedNotices()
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

    #if DEBUG
    /// Shows this state, with no daemon behind it (Demo.swift).
    func demo(
        _ state: DaemonSupervisor.State, version: String? = nil, status: DaemonStatus? = nil,
        conversations: [DeviceConversation] = []
    ) {
        supervisor.demo(state, version: version)
        self.status = status
        deviceConversations = conversations
    }
    #endif

    var client: ControlClient { supervisor.client }
    var paths: DaemonPaths { supervisor.paths }

    // MARK: Lifecycle

    func launch() {
        supervisor.start()
        watchMenu()
        restartPolling()
        updater.mayRelaunch = { [weak self] in
            await self?.mayStop(
                String(localized: "Restart now to update?"), go: String(localized: "Restart"),
                stay: String(localized: "Update When I Quit")) ?? true
        }
        updater.start()
    }

    func shutdown() async {
        pollTask?.cancel()
        pairing.cancel()
        await supervisor.stop()
    }

    /// A daemon started answering.
    private func daemonReachable() {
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
            deviceConversations = []
            statusError = nil
            return
        }
        do throws(ControlError) {
            let peer = try await client.ping()
            guard current == refreshes else { return }
            supervisor.observed(pid: peer.pid, version: peer.version)
            let next = try await client.status()
            let conversations = try await client.deviceConversations()
            guard current == refreshes else { return }
            if next != status { log.debug("status: \(next.logged, privacy: .public)") }
            status = next
            continued.tell(next)
            deviceConversations = conversations
            statusError = nil
        } catch .notRunning {
            guard current == refreshes else { return }
            status = nil
            deviceConversations = []
            supervisor.lostDaemon()
        } catch {
            guard current == refreshes else { return }
            statusError = error.localizedDescription
        }
    }

    // MARK: Menu text

    var menuBarSymbol: String {
        switch supervisor.state {
        case .running, .external:
            attentionLines.isEmpty && !needsLocalNetwork ? "iphone.radiowaves.left.and.right" : "exclamationmark.triangle"
        case .failed, .notBundled: "exclamationmark.triangle"
        default: "iphone"
        }
    }

    /// The menu's first line: whether denrei runs, and how devices reach this Mac.
    var statusLine: String {
        switch supervisor.state {
        case .stopped: String(localized: "The daemon is stopped")
        case .starting: String(localized: "Starting the daemon…")
        case .running, .external: runningLine
        case .restarting(_, let reason):
            String(localized: "The daemon stopped (\(Self.short(reason, limit: 50))); restarting…")
        case .failed: String(localized: "denrei can't start")
        case .notBundled: String(localized: "This build has no bundled daemon")
        }
    }

    /// Why the daemon keeps stopping, under the status line.
    var failureLine: String? {
        if case .failed(let reason) = supervisor.state { Self.short(reason, limit: 60) } else { nil }
    }

    /// A ticket is open, from the pairing window or from `denrei pair`.
    var pairingLine: String? {
        supervisor.isReachable && statusError == nil && status?.pairingOpen == true
            ? String(localized: "A pairing is open") : nil
    }

    var externalLine: String? {
        supervisor.state == .external ? String(localized: "Using a daemon started elsewhere") : nil
    }

    /// The relay carries devices' offers for the internet path: without it, devices reach
    /// this Mac on the local network only.
    private var runningLine: String {
        if let statusError { return String(localized: "On · no answer: \(Self.short(statusError, limit: 50))") }
        guard let status else { return String(localized: "On") }
        let localDown = status.localPath == .down
        switch status.relay {
        case .connected:
            return localDown
                ? String(localized: "On · internet only") : String(localized: "On · local network and internet")
        case .localOnly:
            return localDown ? String(localized: "On · local network off") : String(localized: "On · local network only")
        case .off:
            return localDown
                ? String(localized: "On · local network off (no gateway in this build)")
                : String(localized: "On · local network only (no gateway in this build)")
        case .connecting(nil):
            return localDown
                ? String(localized: "On · local network off · internet path connecting…")
                : String(localized: "On · internet path connecting…")
        case .connecting:
            return localDown
                ? String(localized: "On · local network off · internet path reconnecting…")
                : String(localized: "On · internet path reconnecting…")
        case .unknown: return localDown ? String(localized: "On · local network off") : String(localized: "On")
        }
    }

    /// What needs the user, each a line: devices refused for their revisions (each too-old
    /// one by name, and once if this Mac's app is too old for a device's), and an internet
    /// answer without an address.
    var attentionLines: [String] {
        guard supervisor.isReachable, statusError == nil, let status else { return [] }
        var lines: [String] = []
        for o in status.outdated where o.tooOld == .device {
            lines.append(String(localized: "Update denrei on \(Self.short(o.device, limit: 40))"))
        }
        if status.outdated.contains(where: { $0.tooOld == .mac }) {
            lines.append(String(localized: "A newer app on your device needs this Mac's app updated"))
        }
        if needsLocalNetwork {
            lines.append(String(localized: "Internet path: this Mac found no address for devices"))
        }
        return lines
    }

    /// denrei's agent plugins still installed on this Mac, which denrei doesn't need. Not an
    /// attention line: they do no harm.
    var installedPlugins: [DaemonStatus.Plugin] {
        supervisor.isReachable && statusError == nil ? status?.installedPlugins ?? [] : []
    }

    static let conversationsShown = 30

    /// The conversations devices started or resumed, as the latest poll gave them; nil while
    /// it can't be trusted.
    var conversations: [DeviceConversation]? {
        supervisor.isReachable && statusError == nil && status != nil ? deviceConversations : nil
    }

    /// The conversations from devices, for their submenu: each opens in a terminal, but one
    /// open at the Mac already, held by a process from before a restart, or still without its
    /// first prompt, which says why.
    var conversationLines: [(conversation: DeviceConversation, text: String)] {
        guard let conversations else { return [] }
        return conversations.prefix(Self.conversationsShown).map { c in
            let name = Self.short(c.name, limit: 40)
            let agent = Self.agentName(c.agent)
            guard let place = Self.placeName(c) else {
                return (c, String(localized: "\(name) — \(agent)"))
            }
            return (c, String(localized: "\(name) — \(agent) · \(place)"))
        }
    }

    /// How many conversations the submenu leaves out, if any.
    var moreConversations: String? {
        let more = (conversations?.count ?? 0) - Self.conversationsShown
        return more > 0 ? String(localized: "and \(more) more") : nil
    }

    /// Where a device's conversation is, as its menu item says it.
    static func placeName(_ c: DeviceConversation) -> String? {
        if c.handoff, c.place == .releasing || c.place == .released {
            return String(localized: "Being opened in a terminal")
        }
        if c.empty, !c.busy, c.place != .mac, c.place != .leftover {
            return String(localized: "Needs its first prompt from your device")
        }
        if c.elsewhere { return String(localized: "Open in another app at the Mac") }
        if c.archived { return String(localized: "Archived") }
        switch c.place {
        case .daemon:
            return c.busy ? String(localized: "Running from your device") : String(localized: "Can be opened at the Mac")
        case .releasing, .released: return String(localized: "Can be opened at the Mac")
        case .mac: return String(localized: "Open at the Mac")
        case .leftover: return String(localized: "In use by a process from before denrei restarted")
        case .shared: return c.busy ? String(localized: "Running a turn") : nil
        case .other(let word): return word
        }
    }

    /// Opens a Terminal window that runs `denrei resume` for `c` in its directory, with the
    /// denrei the app bundles, on the control socket the app uses.
    ///
    /// The window comes from a `.command` file opened through Launch Services, not from an
    /// AppleScript to Terminal: opening a file needs no permission to control another app
    /// (Automation), which a script would ask for, and it goes to the terminal the user picked
    /// (`Terminals.open`). The file is created the user's alone, in the app's temporary
    /// directory, and removes itself as it runs.
    func openInTerminal(_ c: DeviceConversation) {
        let helper = BuildInfo.helper
        guard FileManager.default.isExecutableFile(atPath: helper.path) else {
            Alerts.show(
                String(localized: "This build has no bundled denrei"),
                String(localized: "Build the daemon and then the app again; see mac/README.md."))
            return
        }
        let script = ResumeScript.text(
            denrei: helper.path, session: c.id, directory: c.cwd, socket: paths.socket.path)
        let file: URL
        do throws(ControlError) {
            file = try ResumeScript.create(
                script, named: "denrei-resume-\(UUID().uuidString).command",
                in: FileManager.default.temporaryDirectory)
        } catch {
            log.error("cannot write the script: \(error.description, privacy: .public)")
            Alerts.show(String(localized: "The conversation couldn't be opened"), error.localizedDescription)
            return
        }
        Task {
            guard await !Terminals.open(file) else { return }
            try? FileManager.default.removeItem(at: file)
            log.error("cannot open \(file.path, privacy: .public)")
            Alerts.show(
                String(localized: "The conversation couldn't be opened"),
                String(localized: "No app opens shell scripts (.command files) on this Mac."))
        }
    }

    /// Puts the command that opens `c` in a terminal on the pasteboard, to run wherever the
    /// user likes.
    func copyCommand(_ c: DeviceConversation) {
        let environment = ProcessInfo.processInfo.environment
        let moved = environment["DENREI_CONTROL_SOCK"] != nil || environment["DENREI_HOME"] != nil
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(
            ResumeScript.command(
                denrei: BuildInfo.helper.path, session: c.id,
                socket: moved ? paths.socket.path : nil),
            forType: .string)
    }

    /// The terminal app conversations open in, by its bundle identifier; nil: the default
    /// (`Terminals.standard`).
    var terminal: String? = Terminals.chosen {
        didSet { Terminals.chosen = terminal }
    }

    static func agentName(_ agent: String) -> String {
        switch agent {
        case "claude": "Claude Code"
        case "codex": "Codex"
        default: agent
        }
    }

    /// The daemon's own version and local port, for About.
    var daemonVersionLine: String? {
        guard supervisor.isReachable, let v = supervisor.version else { return nil }
        if case .up(let port?) = status?.localPath {
            return String(localized: "Daemon \(v) · port \(String(port))")
        }
        return String(localized: "Daemon \(v)")
    }

    static func short(_ text: String, limit: Int = 80) -> String {
        let line = text.split(whereSeparator: \.isNewline).first.map(String.init) ?? text
        return line.count > limit ? String(line.prefix(limit - 1)) + "…" : line
    }

    // MARK: Actions

    /// The daemon's latest internet answer had no address. On a Mac, Local Network access is
    /// the usual cause: until denrei for Mac may use the local network, the daemon's UDP sends
    /// fail. Devices then connect over the internet only if their own checks come through.
    var needsLocalNetwork: Bool {
        guard supervisor.isReachable, statusError == nil, let status, status.internetNoAddress else { return false }
        if case .connected = status.relay { return true }
        return false
    }

    /// System Settings has no link to the Local Network pane itself: this opens Privacy &
    /// Security, and the menu names the pane.
    func openLocalNetworkSettings() {
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security") {
            NSWorkspace.shared.open(url)
        }
    }

    /// Whether this Mac relays channels to other Macs on its network for its devices. Only
    /// with the internet path: a Mac on the local network only, or a build without a gateway,
    /// can't. The setting reaches only a daemon the app starts.
    private(set) var hub = DaemonSupervisor.hub

    var canBeHub: Bool {
        guard supervisor.state == .running, let status else { return false }
        switch status.relay {
        case .connected, .connecting: return true
        case .localOnly, .off, .unknown: return false
        }
    }

    func setHub(_ on: Bool) {
        guard on != hub else { return }
        Task {
            guard await mayStop(
                String(localized: "Restart denrei now?"), go: String(localized: "Restart"),
                why: String(localized: "This setting takes effect once denrei has restarted.")), on != hub
            else { return }
            hub = on
            UserDefaults.standard.set(on, forKey: DaemonSupervisor.hubKey)
            await supervisor.restart()
        }
    }

    /// The menu's Quit.
    func quit() {
        Task {
            if await mayStop(String(localized: "Quit denrei for Mac?"), go: String(localized: "Quit")) { AppDelegate.quit() }
        }
    }

    /// Whether the daemon may stop: asked when something devices started would be lost by it
    /// (`DeviceConversation.stopLoses`). A daemon started elsewhere isn't stopped with the app.
    func mayStop(
        _ title: String, go: String, stay: String = String(localized: "Cancel"), why: String? = nil
    ) async -> Bool {
        guard !askingToStop else { return false }
        guard supervisor.state == .running else { return true }
        askingToStop = true
        defer { askingToStop = false }
        // Asked now, not as the last poll had it. No answer is no "nothing runs".
        let lost = try? await client.deviceConversations().filter(\.stopLoses)
        if let lost, lost.isEmpty { return true }
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = title
        alert.informativeText = lost.map { Self.stopText($0, why: why) } ?? [
            why, String(localized: "denrei didn't say whether something still runs from your devices. It would stop."),
        ].compactMap(\.self).joined(separator: "\n")
        alert.addButton(withTitle: go)
        alert.addButton(withTitle: stay)
        return await Alerts.present(alert) == .alertFirstButtonReturn
    }

    private var askingToStop = false

    /// What stopping the daemon does to `lost`, a line for each conversation.
    static func stopText(_ lost: [DeviceConversation], why: String?) -> String {
        let shown = 6
        var lines = [why, String(localized: "This stops what these conversations from your devices are doing:")].compactMap(\.self)
        for c in lost.prefix(shown) {
            var parts: [String] = []
            if c.stopsTurn { parts.append(String(localized: "a running turn")) }
            if !c.background.isEmpty {
                parts.append(String(localized: "in the background: \(short(c.background.joined(separator: ", "), limit: 60))"))
            }
            if c.queued > 0 { parts.append(String(localized: "instructions waiting: \(c.queued)")) }
            if c.scheduled { parts.append(String(localized: "a schedule, until your next instruction")) }
            lines.append("• " + String(localized: "\(short(c.name, limit: 40)) — \(parts.formatted(.list(type: .and, width: .narrow)))"))
        }
        if lost.count > shown { lines.append(String(localized: "and \(lost.count - shown) more")) }
        return lines.joined(separator: "\n")
    }

    func openLogs() {
        try? FileManager.default.createDirectory(at: paths.logs, withIntermediateDirectories: true)
        NSWorkspace.shared.open(paths.logs)
    }

    func installCommandLineTool() {
        Task { await CommandLineTool.install(helper: BuildInfo.helper) }
    }
}
