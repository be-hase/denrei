import Darwin
import DenreiControl
import Foundation
import Observation
import os

/// Runs the bundled `denrei daemon` as a child process: starts it, restarts it with a backoff
/// when it exits, gives up after repeated fast failures, and stops it when the app quits.
/// A daemon that someone else started is used as it is.
///
/// Signals go only to processes identified by PID and start time, checked again right
/// before each signal, so a PID that was reused never gets one.
@Observable final class DaemonSupervisor {
    enum State: Equatable {
        case stopped
        case starting
        /// The app's own daemon answers.
        case running
        /// A daemon the app didn't start owns the socket (for example `denrei daemon` in a
        /// terminal). The app talks to it and starts its own when it goes away.
        case external
        /// The daemon exited; it starts again at `at`.
        case restarting(at: Date, reason: String)
        /// The daemon exited too often in a row; the app stopped restarting it.
        case failed(reason: String)
        /// This build has no `Contents/Helpers/denrei`.
        case notBundled
    }

    private(set) var state: State = .stopped
    private(set) var version: String?
    /// Called on the main actor whenever a daemon starts answering: the app's own after
    /// each start, or another one.
    var onReachable: (() -> Void)?

    let paths: DaemonPaths
    let client: ControlClient
    private let helper: URL
    private let log = Logger(subsystem: BuildInfo.bundleID, category: "daemon")

    private var process: Process?
    /// The running child, as identified right after it started.
    private var child: ProcessIdentity?
    private var startedAt: ContinuousClock.Instant?
    private var fastFailures = 0
    /// Bumped by every start and stop, so that late callbacks of an earlier one do nothing.
    private var generation = 0
    /// The daemon process last seen answering.
    private var answeringPID: pid_t?
    private var stopping = false
    /// Set by `stop()`, which a restart doesn't undo.
    private var stopAsked = false
    /// A restart is under way; the menu waits for it.
    private(set) var restarting = false
    private var restartTask: Task<Void, Never>?
    /// `denrei init`, while it runs.
    private var initProcess: ProcessIdentity?
    /// Helpers the app gave up on that may still run: a `denrei init` past its limit while
    /// its signals take effect, and anything that outlived SIGKILL. Quitting kills them.
    private var abandoned: Set<ProcessIdentity> = []
    /// Of those, the ones a start must not run beside (they hold the daemon's or init's
    /// lock): one that outlived SIGKILL, and a `denrei init` from its timeout until it is
    /// gone. With what the menu says about them.
    private var unkillable: [ProcessIdentity: String] = [:]
    /// A left-over daemon being stopped.
    private var stray: ProcessIdentity?
    /// Why the app ended its own daemon, for the menu.
    private var endReason: String?

    /// A run shorter than this counts as a fast failure.
    static let fastFailure: Duration = .seconds(30)
    /// Fast failures in a row before giving up.
    static let maxFastFailures = 5
    static let maxBackoff: Double = 30
    /// How long a started daemon may take to answer, in all.
    static let startupLimit: Duration = .seconds(20)
    /// How long `denrei init` may take.
    static let initLimit: Duration = .seconds(30)
    /// Between SIGTERM and SIGKILL.
    static let stopGrace: Duration = .seconds(5)
    static let quitGrace: Duration = .seconds(3)

    init(paths: DaemonPaths, helper: URL = BuildInfo.helper) {
        self.paths = paths
        self.helper = helper
        client = ControlClient(socketPath: paths.socket.path)
    }

    #if DEBUG
    /// Shows this state, with no daemon behind it (Demo.swift).
    func demo(_ state: State, version: String?) {
        self.state = state
        self.version = version
    }
    #endif

    /// Whether a daemon answers, the app's own or another.
    var isReachable: Bool { state == .running || state == .external }

    var ownsProcess: Bool { child?.isRunning == true }

    var logFile: URL { paths.logs.appending(path: "daemon.stderr.log") }

    private func setState(_ next: State) {
        state = next
    }

    // MARK: Starting

    func start() {
        guard !stopping else { return }
        restartTask?.cancel()
        restartTask = nil
        generation += 1
        let gen = generation
        setState(.starting)
        Task { await launch(gen) }
    }

    /// Whether the daemon relays channels to other Macs on this network, as the menu sets it.
    static var hub: Bool { UserDefaults.standard.bool(forKey: hubKey) }
    static let hubKey = "DenreiHub"

    /// Stops the daemon and starts it again, for a setting it takes at start. One at a time,
    /// and not once the app stops the daemon to quit.
    func restart() async {
        guard !stopping, !restarting else { return }
        restarting = true
        defer { restarting = false }
        await halt()
        guard !stopAsked else { return }
        stopping = false
        fastFailures = 0
        start()
    }

    /// "Try Again" after the app gave up.
    func retry() {
        fastFailures = 0
        start()
    }

    /// A short request: a daemon that is stuck doesn't hold up the start.
    private var probe: ControlClient {
        var c = client
        c.timeout = .seconds(1)
        return c
    }

    private func launch(_ gen: Int) async {
        // One of the app's own that outlived SIGKILL still holds its lock: a new one would
        // only lose it. Once it has exited, starting goes on as usual.
        for (id, _) in unkillable where !id.isRunning {
            unkillable[id] = nil
            abandoned.remove(id)
        }
        if let (_, reason) = unkillable.first {
            fastFailures += 1
            setState(.failed(reason: reason))
            return
        }
        // Found by its identity, not by asking it: a stuck one answers nothing but still
        // holds the daemon's lock.
        let leftover = await stopLeftoverIfRunning()
        guard gen == generation else { return }
        if case .stuck(let reason) = leftover {
            fastFailures += 1
            setState(.failed(reason: reason))
            return
        }
        if let peer = try? await probe.ping() {
            guard gen == generation else { return }
            adoptExternal(pid: peer.pid, version: peer.version)
            return
        }
        guard gen == generation else { return }
        guard FileManager.default.isExecutableFile(atPath: helper.path) else {
            setState(.notBundled)
            return
        }
        async let shell = CommandLineTool.loginShell()
        let initFailure = await runInit()
        let said = await shell
        CommandLineTool.followRename(helper: helper, path: said?.path)
        guard gen == generation, !stopping else { return }
        if let initFailure {
            setState(.failed(reason: initFailure))
            return
        }
        if said == nil { log.error("the login shell didn't say its variables") }
        spawn(gen, shell: said)
    }

    /// The daemon's environment. `shell`: what the user's login shell said; without an answer (a
    /// profile that hangs), what it said last of the variables the daemon needs.
    private static func environment(shell: ShellEnvironment?) -> [String: String] {
        let key = "DenreiShellVariables"
        let said = shell?.variables.filter { ShellEnvironment.daemons.contains($0.key) }
        if let said { UserDefaults.standard.set(said, forKey: key) }
        let last = UserDefaults.standard.dictionary(forKey: key) as? [String: String]
        return ShellEnvironment.daemon(inherited: ProcessInfo.processInfo.environment, said: said ?? last)
    }

    /// How a run of `denrei init` ended, decided once: a late exit after the app gave up on it
    /// changes nothing.
    private final class InitRun {
        enum End { case exited, notStarted, timedOut }
        var waiting: CheckedContinuation<End, Never>?

        func finish(_ end: End) {
            waiting?.resume(returning: end)
            waiting = nil
        }
    }

    /// `denrei init` before each start of the daemon: it makes the host keys when there are
    /// none, and otherwise only looks for them (in the keychain or in files) without reading
    /// them. Returns why it failed, if it did. One that doesn't finish in time is ended
    /// (SIGTERM, then SIGKILL), and the start gives up on it after that even if it never exits
    /// (stuck in the kernel), so a stalled one can't hold the start up.
    private func runInit() async -> String? {
        let p = Process()
        p.executableURL = helper
        p.arguments = ["init"]
        p.standardInput = FileHandle.nullDevice
        if let output = openLog() {
            p.standardOutput = output
            p.standardError = output
        }
        let run = InitRun()
        var watchdog: Task<Void, Never>?
        let end = await withCheckedContinuation { (waiting: CheckedContinuation<InitRun.End, Never>) in
            run.waiting = waiting
            p.terminationHandler = { _ in Task { @MainActor in run.finish(.exited) } }
            do {
                try p.run()
            } catch {
                run.finish(.notStarted)
                return
            }
            let id = ProcessIdentity.of(p.processIdentifier)
            initProcess = id
            watchdog = Task {
                try? await Task.sleep(for: Self.initLimit)
                guard !Task.isCancelled, run.waiting != nil else { return }
                log.error("denrei init didn't finish; stopping it")
                // Decided before the signals: its exit from them is the timeout's. Tracked
                // from now until it is gone: quitting meanwhile kills it too, and Try Again
                // meanwhile fails at once rather than start a second one.
                if let id {
                    abandoned.insert(id)
                    unkillable[id] = String(localized: "denrei init (pid \(String(id.pid))) doesn't stop")
                }
                run.finish(.timedOut)
                await id?.terminate(grace: Self.stopGrace)
                if let id, !id.isRunning {
                    abandoned.remove(id)
                    unkillable[id] = nil
                }
            }
        }
        if end != .timedOut { watchdog?.cancel() }
        switch end {
        case .timedOut:
            // The watchdog stops it (it is in `unkillable` meanwhile); the start doesn't wait.
            initProcess = nil
            return String(localized: "denrei init didn't finish within 30 seconds")
        case .notStarted:
            initProcess = nil
            return String(localized: "Cannot run denrei init")
        case .exited:
            initProcess = nil
            if p.terminationStatus != 0 {
                return lastErrorLine().map(DaemonText.shown) ?? String(localized: "denrei init failed")
            }
            return nil
        }
    }

    private func spawn(_ gen: Int, shell: ShellEnvironment?) {
        let p = Process()
        p.executableURL = helper
        p.environment = Self.environment(shell: shell)
        // The build's gateway, for the relay; the daemon's config may name another. The hub
        // role is the menu's setting, over the config's (docs/spec/04-transport.md#through-a-hub).
        p.arguments = ["daemon"] + (BuildInfo.gateway.isEmpty ? [] : ["--gateway", BuildInfo.gateway])
            + [Self.hub ? "--hub" : "--no-hub"]
        // The rest of the shell's variables are for the agents alone, and may be secrets: not in
        // the daemon's own environment, and in no file.
        let input = shell == nil ? nil : Pipe()
        if input != nil { p.arguments?.append("--agent-env") }
        p.standardInput = input ?? FileHandle.nullDevice
        if let output = openLog() {
            p.standardOutput = output
            p.standardError = output
        }
        p.terminationHandler = { [weak self] proc in
            let status = proc.terminationStatus
            let signaled = proc.terminationReason == .uncaughtSignal
            Task { @MainActor in self?.exited(gen, status: status, signaled: signaled) }
        }
        do {
            try p.run()
        } catch {
            setState(.failed(reason: String(localized: "Cannot start the daemon: \(error.localizedDescription)")))
            return
        }
        if let input, let shell {
            let (writer, bytes) = (input.fileHandleForWriting, shell.encoded)
            // More than a pipe holds waits for the daemon to read.
            Task.detached {
                try? writer.write(contentsOf: bytes)
                try? writer.close()
            }
        }
        process = p
        // Taken at once: the child is ours, and can't have exited and been reaped yet
        // without its termination handler running first, on this actor.
        child = ProcessIdentity.of(p.processIdentifier)
        if let child { remember(child) }
        startedAt = .now
        endReason = nil
        log.info("started denrei daemon (pid \(p.processIdentifier))")
        Task { await waitUntilAnswering(p, gen) }
    }

    private func waitUntilAnswering(_ p: Process, _ gen: Int) async {
        let deadline = ContinuousClock.now + Self.startupLimit
        while ContinuousClock.now < deadline {
            try? await Task.sleep(for: .milliseconds(250))
            guard gen == generation, process === p, p.isRunning else { return }
            guard let peer = try? await probe.ping() else { continue }
            guard gen == generation, process === p else { return }
            guard peer.pid == p.processIdentifier || peer.pid == nil else {
                // Another daemon answers: ours normally exits at once, finding the lock
                // taken, and `exited` adopts the other one. If ours hangs instead, the
                // deadline still ends it.
                continue
            }
            setState(.running)
            version = peer.version
            answeringPID = p.processIdentifier
            onReachable?()
            return
        }
        guard gen == generation, process === p, let id = child else { return }
        // Running but not answering: ended, and started again like a crash.
        log.error("denrei daemon didn't answer; stopping it")
        endReason = String(localized: "it didn't answer within 20 seconds")
        await id.terminate(grace: Self.stopGrace)
        // Normally it is gone now, and `exited` takes over. One that outlived SIGKILL (stuck
        // in the kernel) is given up on: the failure shows with Try Again, and its exit, if
        // it ever comes, belongs to an attempt that is over.
        guard gen == generation, process === p, id.isRunning else { return }
        log.error("denrei daemon (pid \(id.pid)) didn't stop")
        abandoned.insert(id)
        let reason = String(localized: "The daemon (pid \(String(id.pid))) didn't answer within 20 seconds, and doesn't stop")
        unkillable[id] = reason
        generation += 1
        process = nil
        child = nil
        answeringPID = nil
        fastFailures += 1
        setState(.failed(reason: reason))
    }

    private func exited(_ gen: Int, status: Int32, signaled: Bool) {
        guard gen == generation else { return }
        if let child { forget(child) }
        process = nil
        child = nil
        answeringPID = nil
        guard !stopping else { return }
        let ran = startedAt.map { ContinuousClock.now - $0 } ?? .zero
        fastFailures = ran < Self.fastFailure ? fastFailures + 1 : 1
        // The binary reports a fatal error as its last line, "denrei: ...".
        let said = endReason == nil && !signaled ? lastErrorLine() : nil
        let reason =
            endReason
            ?? (signaled
                ? String(localized: "stopped by signal \(String(status))")
                : said.map(DaemonText.shown) ?? String(localized: "exited with status \(String(status))"))
        let logged = endReason == nil ? said ?? "no error line" : "it didn't answer in time"
        log.error("denrei daemon exited (\(signaled ? "signal" : "status") \(status)): \(logged, privacy: .public)")
        Task {
            switch await stopLeftoverIfRunning() {
            case .none:
                break
            case .stopped:
                // A daemon of an earlier run held the lock; the next start has it free. It
                // counts toward the limit like any restart.
                guard gen == generation, !stopping else { return }
                if fastFailures >= Self.maxFastFailures {
                    setState(.failed(reason: reason))
                } else {
                    start()
                }
                return
            case .stuck(let why):
                guard gen == generation, !stopping else { return }
                setState(.failed(reason: why))
                return
            }
            // It may have lost the socket to a daemon started meanwhile.
            if let peer = try? await probe.ping() {
                guard gen == generation else { return }
                fastFailures = 0
                adoptExternal(pid: peer.pid, version: peer.version)
                return
            }
            guard gen == generation, !stopping else { return }
            if fastFailures >= Self.maxFastFailures {
                setState(.failed(reason: reason))
                return
            }
            let delay = min(Self.maxBackoff, pow(2, Double(fastFailures - 1)))
            setState(.restarting(at: Date.now.addingTimeInterval(delay), reason: reason))
            restartTask = Task {
                try? await Task.sleep(for: .seconds(delay))
                guard !Task.isCancelled, gen == generation else { return }
                start()
            }
        }
    }

    // MARK: Another daemon

    private func adoptExternal(pid: pid_t?, version: String?) {
        setState(.external)
        self.version = version
        if answeringPID != pid || pid == nil {
            answeringPID = pid
            onReachable?()
        }
    }

    /// What a status poll saw. A different process answering means the daemon restarted.
    func observed(pid: pid_t?, version: String?) {
        guard isReachable, let pid else { return }
        self.version = version
        if pid != answeringPID {
            answeringPID = pid
            onReachable?()
        }
    }

    /// A poll found no daemon. If it was another one, the app starts its own.
    func lostDaemon() {
        if state == .external {
            log.notice("the daemon started elsewhere went away; starting the bundled one")
            answeringPID = nil
            start()
        }
    }

    // MARK: A daemon left over

    /// The daemon an earlier run of the app started and didn't get to stop: the very
    /// process that run recorded (PID and start time), orphaned (its parent is launchd),
    /// and still running a daemon bundled in the app. That may be an earlier copy of the app:
    /// an update moves the old one away while its daemon still runs. A daemon started
    /// through the installed command-line tool is never recorded, so it is none of these.
    private func isLeftOver(_ id: ProcessIdentity) -> Bool {
        guard id.isRunning, id.parent == 1, let path = id.executable?.path else { return false }
        return path == helper.resolvingSymlinksInPath().path || path.hasSuffix("/Contents/Helpers/denrei")
    }

    /// Stops the left-over daemons, if there are any. Returns whether there were.
    enum LeftoverScan: Equatable {
        case none
        case stopped
        /// One didn't end even after SIGKILL, and still holds the daemon's lock.
        case stuck(String)
    }

    /// Stops the left-over daemons, if there are any. Every start looks again, Try Again
    /// included: a daemon another instance of the app still held at one start may be left
    /// over at the next.
    private func stopLeftoverIfRunning() async -> LeftoverScan {
        let candidates = recorded.filter { $0 != child }
        var scan = LeftoverScan.none
        for id in candidates {
            guard isLeftOver(id) else {
                // Forgotten only once it has ended: a daemon whose app still runs (another
                // instance) may yet be left over, and the next launch looks again.
                if !id.isRunning { forget(id) }
                continue
            }
            log.notice("stopping a daemon left over from an earlier run (pid \(id.pid))")
            stray = id
            await id.terminate(grace: Self.stopGrace)
            stray = nil
            if id.isRunning {
                log.error("the left-over daemon (pid \(id.pid)) didn't stop")
                scan = .stuck(String(localized: "A daemon left over from an earlier run (pid \(String(id.pid))) doesn't stop"))
            } else {
                forget(id)
                if scan == .none { scan = .stopped }
            }
        }
        return scan
    }

    /// The daemon processes the app started for this socket and hasn't seen end, kept
    /// across runs. Each start adds its own, each end removes its own, so instances of the
    /// app never drop each other's.
    private var recorded: [ProcessIdentity] {
        get {
            let all = UserDefaults.standard.dictionary(forKey: Self.recordKey) as? [String: Data]
            guard let data = all?[paths.socket.path] else { return [] }
            return (try? JSONDecoder().decode([ProcessIdentity].self, from: data)) ?? []
        }
        set {
            var all = UserDefaults.standard.dictionary(forKey: Self.recordKey) as? [String: Data] ?? [:]
            all[paths.socket.path] = newValue.isEmpty ? nil : try? JSONEncoder().encode(newValue)
            UserDefaults.standard.set(all, forKey: Self.recordKey)
        }
    }

    private func remember(_ id: ProcessIdentity) {
        recorded = recorded.filter { $0 != id && $0.isRunning } + [id]
    }

    private func forget(_ id: ProcessIdentity) {
        recorded = recorded.filter { $0 != id }
    }

    static let recordKey = "DenreiDaemonProcesses"

    // MARK: Stopping

    /// Stops the app's daemon: SIGTERM, then SIGKILL if it is still running after a few
    /// seconds. A daemon started elsewhere is left alone.
    func stop() async {
        stopAsked = true
        await halt()
    }

    private func halt() async {
        stopping = true
        generation += 1
        restartTask?.cancel()
        // A left-over daemon being stopped gets no more time.
        stray?.send(SIGKILL)
        if let id = initProcess {
            await id.terminate(grace: .seconds(1))
        }
        for id in abandoned { id.send(SIGKILL) }
        if let id = child {
            await id.terminate(grace: Self.quitGrace)
            if !id.isRunning { log.info("denrei daemon stopped") }
        }
        // Only the record of the app's own daemon, once it ended: another instance's stays.
        if let id = child, !id.isRunning { forget(id) }
        process = nil
        child = nil
        setState(.stopped)
    }

    // MARK: Log

    /// The daemon's standard output and error, appended to one file in its log directory.
    private func openLog() -> FileHandle? {
        let fm = FileManager.default
        do {
            try fm.createDirectory(at: paths.logs, withIntermediateDirectories: true)
            let url = logFile
            if let size = try? fm.attributesOfItem(atPath: url.path)[.size] as? Int,
                size > 5_000_000
            {
                let old = paths.logs.appending(path: "daemon.stderr.log.1")
                // Only an old log file is replaced, never a folder.
                if (try? fm.attributesOfItem(atPath: old.path)[.type] as? FileAttributeType) == .typeRegular {
                    try? fm.removeItem(at: old)
                }
                try? fm.moveItem(at: url, to: old)
            }
            if !fm.fileExists(atPath: url.path) {
                fm.createFile(atPath: url.path, contents: nil, attributes: [.posixPermissions: 0o600])
            }
            let handle = try FileHandle(forWritingTo: url)
            try handle.seekToEnd()
            return handle
        } catch {
            let e = error as NSError
            log.error("cannot open the daemon log: \(e.domain, privacy: .public) \(e.code)")
            return nil
        }
    }

    /// The fatal error the daemon reported as its last line ("denrei: ..."), if it did.
    private func lastErrorLine() -> String? {
        guard let handle = try? FileHandle(forReadingFrom: logFile) else { return nil }
        defer { try? handle.close() }
        let end = (try? handle.seekToEnd()) ?? 0
        try? handle.seek(toOffset: end > 4096 ? end - 4096 : 0)
        guard let data = try? handle.readToEnd() else { return nil }
        let text = String(decoding: data, as: UTF8.self)
            .replacing(/\u{1B}\[[0-9;]*m/, with: "")
        let prefix = "denrei: "
        guard let line = text.split(whereSeparator: \.isNewline).last, line.hasPrefix(prefix)
        else { return nil }
        return String(line.dropFirst(prefix.count)).trimmingCharacters(in: .whitespaces)
    }
}
