import Darwin
import Foundation
import Observation
import RCAControl
import os

/// Runs the bundled `rca daemon` as a child process: starts it, restarts it with a backoff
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
        /// A daemon the app didn't start owns the socket (for example `rca daemon` in a
        /// terminal). The app talks to it and starts its own when it goes away.
        case external
        /// The daemon exited; it starts again at `at`.
        case restarting(at: Date, reason: String)
        /// The daemon exited too often in a row; the app stopped restarting it.
        case failed(reason: String)
        /// This build has no `Contents/Helpers/rca`.
        case notBundled
    }

    private(set) var state: State = .stopped
    private(set) var version: String?
    /// Called on the main actor whenever a daemon starts answering: the app's own after
    /// each start, or another one. What the daemon must hear at its start goes here.
    var onReachable: (() -> Void)?
    /// Called when the daemon that answered is gone, or being replaced.
    var onUnreachable: (() -> Void)?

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
    private var restartTask: Task<Void, Never>?
    /// `rca init`, while it runs.
    private var initProcess: ProcessIdentity?
    /// A left-over daemon being stopped.
    private var stray: ProcessIdentity?
    /// Daemons an earlier run of the app started and didn't get to stop.
    private var leftovers: [ProcessIdentity]
    /// Why the app ended its own daemon, for the menu.
    private var endReason: String?

    /// A run shorter than this counts as a fast failure.
    static let fastFailure: Duration = .seconds(30)
    /// Fast failures in a row before giving up.
    static let maxFastFailures = 5
    static let maxBackoff: Double = 30
    /// How long a started daemon may take to answer, in all.
    static let startupLimit: Duration = .seconds(20)
    /// Between SIGTERM and SIGKILL.
    static let stopGrace: Duration = .seconds(5)
    static let quitGrace: Duration = .seconds(3)

    init(paths: DaemonPaths, helper: URL = BuildInfo.helper) {
        self.paths = paths
        self.helper = helper
        client = ControlClient(socketPath: paths.socket.path)
        leftovers = []
        leftovers = recorded
    }

    /// Whether a daemon answers, the app's own or another.
    var isReachable: Bool { state == .running || state == .external }

    var ownsProcess: Bool { child?.isRunning == true }

    var logFile: URL { paths.logs.appending(path: "daemon.stderr.log") }

    private func setState(_ next: State) {
        let was = isReachable
        state = next
        if was, !isReachable { onUnreachable?() }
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
        // Found by its identity, not by asking it: a stuck one answers nothing but still
        // holds the daemon's lock.
        if await stopLeftoverIfRunning() {
            guard gen == generation else { return }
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
        await createKeysIfNeeded()
        guard gen == generation, !stopping else { return }
        spawn(gen)
    }

    /// `rca init` on the first start: the host keys.
    private func createKeysIfNeeded() async {
        let keys = paths.data.appending(path: "host_sign.pem")
        guard !FileManager.default.fileExists(atPath: keys.path) else { return }
        let p = Process()
        p.executableURL = helper
        p.arguments = ["init"]
        p.standardInput = FileHandle.nullDevice
        if let output = openLog() {
            p.standardOutput = output
            p.standardError = output
        }
        await withCheckedContinuation { (done: CheckedContinuation<Void, Never>) in
            p.terminationHandler = { _ in done.resume() }
            do {
                try p.run()
                initProcess = ProcessIdentity.of(p.processIdentifier)
            } catch {
                done.resume()
            }
        }
        initProcess = nil
    }

    private func spawn(_ gen: Int) {
        let p = Process()
        p.executableURL = helper
        p.arguments = ["daemon"]
        p.standardInput = FileHandle.nullDevice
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
            setState(.failed(reason: "Cannot start the daemon: \(error.localizedDescription)"))
            return
        }
        process = p
        // Taken at once: the child is ours, and can't have exited and been reaped yet
        // without its termination handler running first, on this actor.
        child = ProcessIdentity.of(p.processIdentifier)
        if let child { remember(child) }
        startedAt = .now
        endReason = nil
        log.info("started rca daemon (pid \(p.processIdentifier))")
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
        log.error("rca daemon didn't answer; stopping it")
        endReason = String(localized: "it didn't answer within 20 seconds")
        await id.terminate(grace: Self.stopGrace)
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
        // The binary reports a fatal error as its last line, "rca: ...".
        let reason =
            endReason
            ?? (signaled
                ? "stopped by signal \(status)"
                : lastErrorLine() ?? "exited with status \(status)")
        log.error("rca daemon exited (\(status)): \(reason, privacy: .public)")
        Task {
            if await stopLeftoverIfRunning() {
                // A daemon of an earlier run held the lock; the next start has it free.
                guard gen == generation, !stopping else { return }
                start()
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
            onUnreachable?()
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
    /// and still running the bundled binary. A daemon started through the installed
    /// command-line tool runs the same binary but is none of the others.
    private func isLeftOver(_ id: ProcessIdentity) -> Bool {
        id.isRunning && id.parent == 1
            && id.executable?.path == helper.resolvingSymlinksInPath().path
    }

    /// Stops the left-over daemons, if there are any. Returns whether there were.
    private func stopLeftoverIfRunning() async -> Bool {
        let candidates = leftovers
        leftovers = []
        var stopped = false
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
            if !id.isRunning { forget(id) }
            stopped = true
        }
        return stopped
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

    static let recordKey = "RCADaemonProcesses"

    // MARK: Stopping

    /// Stops the app's daemon: SIGTERM, then SIGKILL if it is still running after a few
    /// seconds. A daemon started elsewhere is left alone.
    func stop() async {
        stopping = true
        generation += 1
        restartTask?.cancel()
        // A left-over daemon being stopped gets no more time.
        stray?.send(SIGKILL)
        if let id = initProcess {
            await id.terminate(grace: .seconds(1))
        }
        if let id = child {
            await id.terminate(grace: Self.quitGrace)
            if !id.isRunning { log.info("rca daemon stopped") }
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
            log.error("cannot open the daemon log: \(error.localizedDescription, privacy: .public)")
            return nil
        }
    }

    /// The fatal error the daemon reported as its last line ("rca: ..."), if it did.
    private func lastErrorLine() -> String? {
        guard let handle = try? FileHandle(forReadingFrom: logFile) else { return nil }
        defer { try? handle.close() }
        let end = (try? handle.seekToEnd()) ?? 0
        try? handle.seek(toOffset: end > 4096 ? end - 4096 : 0)
        guard let data = try? handle.readToEnd() else { return nil }
        let text = String(decoding: data, as: UTF8.self)
            .replacing(/\u{1B}\[[0-9;]*m/, with: "")
        guard let line = text.split(whereSeparator: \.isNewline).last, line.hasPrefix("rca: ")
        else { return nil }
        return String(line.dropFirst(5)).trimmingCharacters(in: .whitespaces)
    }
}
