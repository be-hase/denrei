import Darwin
import Foundation

/// A process, told apart from any later one that gets the same PID by its start time.
/// Signals go only to a process whose identity is checked again right before.
public struct ProcessIdentity: Sendable, Hashable, Codable {
    public var pid: pid_t
    /// Start time, microseconds since the epoch.
    public var started: UInt64

    public init(pid: pid_t, started: UInt64) {
        self.pid = pid
        self.started = started
    }

    /// The running process with this PID, or `nil` if there is none.
    public static func of(_ pid: pid_t) -> ProcessIdentity? {
        info(pid).map { ProcessIdentity(pid: pid, started: $0.started) }
    }

    /// Whether this very process still runs.
    public var isRunning: Bool { Self.of(pid) == self }

    /// Its parent's PID, while it runs.
    public var parent: pid_t? {
        guard let i = Self.info(pid), i.started == started else { return nil }
        return i.ppid
    }

    /// Its executable, symbolic links resolved, while it runs.
    public var executable: URL? {
        var buf = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
        guard proc_pidpath(pid, &buf, UInt32(buf.count)) > 0, isRunning else { return nil }
        let bytes = buf.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }
        return URL(filePath: String(decoding: bytes, as: UTF8.self)).resolvingSymlinksInPath()
    }

    /// Sends `signal` if this process still runs. Returns whether it was sent.
    ///
    /// Accepted: between the check and `kill` the process could exit and its PID be taken
    /// by a new one. macOS has no handle to signal a process by, and the window is the
    /// time of two system calls; a PID is reused only after the whole PID space wrapped.
    @discardableResult
    public func send(_ signal: Int32) -> Bool {
        guard isRunning else { return false }
        return kill(pid, signal) == 0
    }

    /// SIGTERM, then SIGKILL if it still runs after `grace`. Returns once it is gone, or
    /// shortly after the SIGKILL.
    public func terminate(grace: Duration) async {
        guard send(SIGTERM) else { return }
        let deadline = ContinuousClock.now + grace
        while isRunning {
            if ContinuousClock.now >= deadline {
                send(SIGKILL)
                let end = ContinuousClock.now + .seconds(1)
                while isRunning, ContinuousClock.now < end {
                    try? await Task.sleep(for: .milliseconds(20))
                }
                return
            }
            try? await Task.sleep(for: .milliseconds(20))
        }
    }

    private static func info(_ pid: pid_t) -> (started: UInt64, ppid: pid_t)? {
        guard pid > 0 else { return nil }
        var bsd = proc_bsdinfo()
        let size = Int32(MemoryLayout<proc_bsdinfo>.size)
        guard proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &bsd, size) == size else { return nil }
        // A zombie keeps its PID until it is reaped; it isn't running.
        if bsd.pbi_status == UInt32(SZOMB) { return nil }
        let started = bsd.pbi_start_tvsec * 1_000_000 + bsd.pbi_start_tvusec
        return (started, pid_t(bsd.pbi_ppid))
    }
}
