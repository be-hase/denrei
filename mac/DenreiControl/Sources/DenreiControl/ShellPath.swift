import Foundation

/// The `PATH` the daemon is started with. An app started from the Finder, or at login, has
/// `launchd`'s, without the directories the user's shell adds: an agent would find neither the
/// tools it is told to run there nor the commands of its MCP servers (`npx`, `uvx`).
public enum ShellPath {
    /// `shell`'s directories, as the user's login shell has them, then those of `inherited`, the
    /// app's own, that it lacks. Only absolute ones, each once: a relative one would have a project
    /// supply the commands run in it. With none, the system's.
    public static func merged(shell: String?, inherited: String?) -> String {
        var seen: Set<Substring> = []
        let all = [shell, inherited].compactMap(\.self).flatMap { $0.split(separator: ":") }
        let kept = all.filter { $0.hasPrefix("/") && seen.insert($0).inserted }
        return kept.isEmpty ? "/usr/bin:/bin:/usr/sbin:/sbin" : kept.joined(separator: ":")
    }
}
