import Foundation

/// The variables the user's login shell sets, as an app started from the Finder or at login
/// lacks them.
public struct ShellEnvironment: Sendable, Equatable {
    public var variables: [String: String]

    public init(variables: [String: String]) { self.variables = variables }

    /// What the shell is to run: its variables between two marks, since a profile may print too.
    public static let command = "printf '\\n\(mark)\\n'; /usr/bin/env -0; printf '\(mark)'"
    private static let mark = "__DENREI_ENVIRONMENT__"

    /// Reads what `command` printed; nil when it isn't all there.
    public init?(output: Data) {
        let open = Data("\n\(Self.mark)\n".utf8)
        guard let start = output.range(of: open),
              // After the last one's NUL: a value may have the mark in it.
              let end = output.range(of: Data("\0\(Self.mark)".utf8), in: start.upperBound..<output.endIndex)
        else { return nil }
        variables = [:]
        for entry in output[start.upperBound..<end.lowerBound].split(separator: 0) {
            guard let text = String(data: Data(entry), encoding: .utf8), let at = text.firstIndex(of: "="),
                  at > text.startIndex else { continue }
            variables[String(text[..<at])] = String(text[text.index(after: at)...])
        }
    }

    public var path: String? { variables["PATH"] }

    /// What the daemon needs itself, and is no secret: where commands are, and where the agents
    /// keep their conversations and logins when that isn't the usual place.
    public static let daemons = ["PATH", "CLAUDE_CONFIG_DIR", "CODEX_HOME"]

    /// The environment to start the daemon with: the app's own (`inherited`) with `said`, those of
    /// `daemons` the shell has (nil: it never said). One it doesn't have, the daemon hasn't either,
    /// nor one that isn't an absolute path, which would be another place in each directory.
    public static func daemon(inherited: [String: String], said: [String: String]?) -> [String: String] {
        var all = clean(inherited)
        if let said {
            for name in daemons where name != "PATH" { all[name] = said[name].flatMap { $0.hasPrefix("/") ? $0 : nil } }
        }
        all["PATH"] = ShellPath.merged(shell: said?["PATH"], inherited: inherited["PATH"])
        return all
    }

    /// The app's environment without what marks a child of a Claude Code session, which the app may
    /// have been opened from.
    public static func clean(_ inherited: [String: String]) -> [String: String] {
        inherited.filter { !($0.key == "CLAUDECODE" || $0.key == "CLAUDE_PID" || $0.key.hasPrefix("CLAUDE_CODE_")) }
    }

    /// As the daemon reads them on its input (`--agent-env`): `NAME=value`, each ended by a NUL.
    public var encoded: Data {
        variables.reduce(into: Data()) { all, v in all.append(contentsOf: Array("\(v.key)=\(v.value)\0".utf8)) }
    }
}
