import AppKit
import DenreiControl

/// denrei's agent plugins that are still installed: says that they aren't needed, with the
/// commands that remove them. The app removes nothing itself.
enum InstalledPlugins {
    /// Whether the message is open, so a second choice of the menu item doesn't show it twice.
    private static var showing = false

    static func explain(_ plugins: [DaemonStatus.Plugin]) {
        guard !showing else { return }
        showing = true
        Task {
            defer { showing = false }
            guard await Alerts.present(alert(plugins)) == .alertFirstButtonReturn else { return }
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(commands(plugins), forType: .string)
        }
    }

    static func alert(_ plugins: [DaemonStatus.Plugin]) -> NSAlert {
        let alert = NSAlert()
        alert.alertStyle = .informational
        alert.messageText = String(localized: "Denrei's plugins aren't needed anymore")
        alert.informativeText = String(
            localized:
                "The ones installed for Claude Code and Codex do nothing. To remove them, run this in a terminal, then restart the sessions that run:\n\n\(commands(plugins))")
        alert.addButton(withTitle: String(localized: "Copy Commands"))
        alert.addButton(withTitle: String(localized: "Close"))
        return alert
    }

    /// One command a line, as a terminal takes them pasted.
    static func commands(_ plugins: [DaemonStatus.Plugin]) -> String {
        plugins.flatMap(\.remove).joined(separator: "\n")
    }
}
