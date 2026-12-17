import Foundation

/// Where the daemon keeps its files, resolved the way the daemon does: `DENREI_HOME` moves
/// everything, `DENREI_CONTROL_SOCK` moves only the socket.
public struct DaemonPaths: Sendable, Equatable {
    public var data: URL
    public var socket: URL
    public var logs: URL

    public init(data: URL, socket: URL, logs: URL) {
        self.data = data
        self.socket = socket
        self.logs = logs
    }

    public static func resolve(
        environment env: [String: String] = ProcessInfo.processInfo.environment
    ) -> DaemonPaths {
        var paths: DaemonPaths
        if let root = env["DENREI_HOME"], !root.isEmpty {
            let r = URL(filePath: root, directoryHint: .isDirectory)
            paths = DaemonPaths(
                data: r, socket: r.appending(path: "control.sock"),
                logs: r.appending(path: "logs", directoryHint: .isDirectory))
        } else {
            let home = URL(
                filePath: env["HOME"].flatMap { $0.isEmpty ? nil : $0 } ?? NSHomeDirectory(),
                directoryHint: .isDirectory)
            let data = home.appending(path: "Library/Application Support/denrei", directoryHint: .isDirectory)
            paths = DaemonPaths(
                data: data, socket: data.appending(path: "control.sock"),
                logs: home.appending(path: "Library/Logs/denrei", directoryHint: .isDirectory))
        }
        if let sock = env["DENREI_CONTROL_SOCK"], !sock.isEmpty {
            paths.socket = URL(filePath: sock)
        }
        return paths
    }
}
