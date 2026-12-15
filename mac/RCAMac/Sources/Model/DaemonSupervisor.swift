import Darwin
import Foundation
import Observation
import RCAControl
import os

/// Runs the bundled `rca daemon` as a child process: starts it, restarts it with a backoff
/// when it exits, gives up after repeated fast failures, and stops it when the app quits.
/// A daemon that someone else started is used as it is.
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

    let paths: DaemonPaths
    let client: ControlClient
    private let helper: URL
    private let log = Logger(subsystem: BuildInfo.bundleID, category: "daemon")

    private var process: Process?
    private var startedAt: ContinuousClock.Instant?
    private var fastFailures = 0
    /// Bumped by every start and stop, so that late callbacks of an earlier one do nothing.
    private var generation = 0
    /// The daemon process last seen answering.
    private var answeringPID: pid_t?
    private var stopping = false
    private var restartTask: Task<Void, Never>?
    /// `rca init`, while it runs.
    private var initProcess: Process?
    /// A left-over daemon being stopped.
    private var strayPID: pid_t?
    /// The daemon the previous run of the app started, if it didn't get to stop it.
    private var leftoverPID: pid_t?
    /// Why the app ended its own daemon, for the menu.
    private var endReason: String?

    /// A run shorter than this counts as a fast failure.
    static let fastFailure: Duration = .seconds(30)
    /// Fast failures in a row before giving up.
    static let maxFastFailures = 5
    static let maxBackoff: Double = 30

    init(paths: DaemonPaths, helper: URL = BuildInfo.helper) {
        self.paths = paths
        self.helper = helper
        client = ControlClient(socketPath: paths.socket.path)
        leftoverPID = recordedPID
    }

    /// Whether a daemon answers, the app's own or another.
    var isReachable: Bool { state == .running || state == .external }

    var ownsProcess: Bool { process?.isRunning == true }

    var logFile: URL { paths.logs.appending(path: "daemon.stderr.log") }

    // MARK: Starting

    func start() {
        guard !stopping else { return }
        restartTask?.cancel()
        restartTask = nil
        generation += 1
        let gen = generation
        state = .starting
        Task { await launch(gen) }
    }

    /// "Try Again" after the app gave up.
    func retry() {
        fastFailures = 0
        start()
    }

    private var probe: ControlClient {
        var c = client
        c.timeout = .seconds(2)
        return c
    }

    private func launch(_ gen: Int) async {
        if let peer = try? await probe.ping() {
            guard gen == generation else { return }
            if let pid = peer.pid, isLeftOver(pid) {
                await stopStray(pid)
                guard gen == generation else { return }
            } else {
                adoptExternal(pid: peer.pid, version: peer.version)
                return
            }
        }
        guard FileManager.default.isExecutableFile(atPath: helper.path) else {
            state = .notBundled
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
        initProcess = p
        await withCheckedContinuation { (done: CheckedContinuation<Void, Never>) in
            p.terminationHandler = { _ in done.resume() }
            do {
                try p.run()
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
            state = .failed(reason: "Cannot start the daemon: \(error.localizedDescription)")
            return
        }
        process = p
        startedAt = .now
        endReason = nil
        recordedPID = p.processIdentifier
        log.info("started rca daemon (pid \(p.processIdentifier))")
        Task { await waitUntilAnswering(p, gen) }
    }

    private func waitUntilAnswering(_ p: Process, _ gen: Int) async {
        for _ in 0..<60 {
            try? await Task.sleep(for: .milliseconds(250))
            guard gen == generation, process === p, p.isRunning else { return }
            guard let peer = try? await probe.ping() else { continue }
            guard gen == generation, process === p else { return }
            if peer.pid == p.processIdentifier || peer.pid == nil {
                state = .running
                version = peer.version
                answeringPID = p.processIdentifier
                onReachable?()
            }
            // Another daemon answers: ours exits on its own, and `exited` sees to the other.
            return
        }
        guard gen == generation, process === p, p.isRunning else { return }
        // Running but not answering: ended, and started again like a crash.
        log.error("rca daemon didn't answer; stopping it")
        endReason = String(localized: "it didn't answer within 15 seconds")
        p.terminate()
    }

    private func exited(_ gen: Int, status: Int32, signaled: Bool) {
        guard gen == generation else { return }
        process = nil
        answeringPID = nil
        recordedPID = nil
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
            // It may have lost the socket to a daemon started meanwhile.
            if let peer = try? await probe.ping() {
                guard gen == generation else { return }
                if let pid = peer.pid, isLeftOver(pid) {
                    // A daemon of an earlier run that wasn't answering yet when this one
                    // started holds the socket.
                    await stopStray(pid)
                    guard gen == generation else { return }
                    start()
                    return
                }
                fastFailures = 0
                adoptExternal(pid: peer.pid, version: peer.version)
                return
            }
            guard gen == generation, !stopping else { return }
            if fastFailures >= Self.maxFastFailures {
                state = .failed(reason: reason)
                return
            }
            let delay = min(Self.maxBackoff, pow(2, Double(fastFailures - 1)))
            state = .restarting(at: Date.now.addingTimeInterval(delay), reason: reason)
            restartTask = Task {
                try? await Task.sleep(for: .seconds(delay))
                guard !Task.isCancelled, gen == generation else { return }
                start()
            }
        }
    }

    // MARK: Another daemon

    private func adoptExternal(pid: pid_t?, version: String?) {
        state = .external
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

    /// The daemon of an earlier run of the app that didn't get to stop it: the process that
    /// run started for this socket, still running the bundled binary. (A daemon
    /// started through the installed command-line tool runs the same binary, so the binary
    /// alone doesn't tell.)
    private func isLeftOver(_ pid: pid_t) -> Bool {
        leftoverPID == pid && isBundledHelper(pid)
    }

    /// The daemon process the app last started for this socket, kept across runs.
    private var recordedPID: pid_t? {
        get {
            let all = UserDefaults.standard.dictionary(forKey: Self.pidsKey) as? [String: Int]
            return all?[paths.socket.path].map { pid_t($0) }
        }
        set {
            var all = UserDefaults.standard.dictionary(forKey: Self.pidsKey) as? [String: Int] ?? [:]
            all[paths.socket.path] = newValue.map { Int($0) }
            UserDefaults.standard.set(all, forKey: Self.pidsKey)
        }
    }

    static let pidsKey = "RCADaemonPIDs"

    private func isBundledHelper(_ pid: pid_t) -> Bool {
        var buf = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
        guard proc_pidpath(pid, &buf, UInt32(buf.count)) > 0 else { return false }
        let bytes = buf.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }
        let path = URL(filePath: String(decoding: bytes, as: UTF8.self)).resolvingSymlinksInPath().path
        return path == helper.resolvingSymlinksInPath().path
    }

    private func stopStray(_ pid: pid_t) async {
        log.notice("stopping a daemon left over from an earlier run (pid \(pid))")
        strayPID = pid
        defer { strayPID = nil }
        await Self.end(pid, after: .seconds(5))
        leftoverPID = nil
    }

    /// SIGTERM, then SIGKILL if `pid` is still running after `grace`.
    private static func end(_ pid: pid_t, after grace: Duration) async {
        kill(pid, SIGTERM)
        let deadline = ContinuousClock.now + grace
        while kill(pid, 0) == 0 {
            if ContinuousClock.now >= deadline {
                kill(pid, SIGKILL)
                return
            }
            try? await Task.sleep(for: .milliseconds(50))
        }
    }

    // MARK: Stopping

    /// Stops the app's daemon: SIGTERM, then SIGKILL if it is still running after a few
    /// seconds. A daemon started elsewhere is left alone.
    func stop() async {
        stopping = true
        generation += 1
        restartTask?.cancel()
        if let p = initProcess, p.isRunning {
            p.terminate()
        }
        if let pid = strayPID {
            // Its stop was under way: it gets no more time.
            kill(pid, SIGKILL)
        }
        guard let p = process, p.isRunning else {
            state = .stopped
            return
        }
        let pid = p.processIdentifier
        p.terminate()
        let deadline = ContinuousClock.now + .seconds(3)
        while p.isRunning, ContinuousClock.now < deadline {
            try? await Task.sleep(for: .milliseconds(50))
        }
        if p.isRunning {
            log.error("rca daemon didn't stop in time; killing it")
            kill(pid, SIGKILL)
            let deadline = ContinuousClock.now + .seconds(1)
            while p.isRunning, ContinuousClock.now < deadline {
                try? await Task.sleep(for: .milliseconds(50))
            }
        }
        process = nil
        recordedPID = nil
        state = .stopped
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
                try? fm.removeItem(at: old)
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
