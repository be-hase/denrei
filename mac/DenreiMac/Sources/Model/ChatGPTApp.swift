import AppKit
import DenreiControl
import os

/// Opens the ChatGPT app on the Codex app-server that the terminal and denrei use, so that all of
/// them can have a conversation open at once
/// (docs/spec/08-setup-and-operations.md#one-codex-for-the-chatgpt-app-too).
enum ChatGPTApp {
    static let bundleID = "com.openai.codex"
    private static let log = Logger(subsystem: BuildInfo.bundleID, category: "chatgpt")
    /// Whether it is being asked about or opened, so a second choice of the menu item does nothing.
    private static var busy = false

    /// Where it is installed.
    static var installed: URL? { NSWorkspace.shared.urlForApplication(withBundleIdentifier: bundleID) }

    static func share(client: ControlClient) {
        guard !busy else { return }
        busy = true
        Task {
            defer { busy = false }
            guard await Alerts.present(question(running: !running.isEmpty)) == .alertFirstButtonReturn else { return }
            if let failure = await open(client: client) {
                Alerts.show(String(localized: "ChatGPT couldn't be opened with shared conversations"), failure)
            }
        }
    }

    static func question(running: Bool) -> NSAlert {
        let alert = NSAlert()
        alert.alertStyle = .informational
        alert.messageText = String(localized: "Share Codex conversations with ChatGPT?")
        let what = String(localized: "The same conversation can then be open in ChatGPT, in a terminal and on your iPhone at the same time.")
        let restart = String(localized: "ChatGPT quits and opens again. What Codex is doing in it stops.")
        let limits = String(localized: "This lasts until you quit ChatGPT. It isn't an official setting, so an update of ChatGPT may end it.")
        alert.informativeText = [running ? what + "\n\n" + restart : what, limits].joined(separator: "\n\n")
        alert.addButton(withTitle: running ? String(localized: "Reopen ChatGPT") : String(localized: "Open ChatGPT"))
        alert.addButton(withTitle: String(localized: "Cancel"))
        return alert
    }

    private static var running: [NSRunningApplication] {
        NSRunningApplication.runningApplications(withBundleIdentifier: bundleID).filter { !$0.isTerminated }
    }

    /// Why it couldn't be opened; nil once it is.
    private static func open(client: ControlClient) async -> String? {
        // First, so that ChatGPT is left alone when this can't work.
        let address: String
        do throws(ControlError) {
            let socket = try await client.residentCodex()
            guard let at = CodexSharing.address(socket: socket) else {
                return String(localized: "Codex's folder has a name ChatGPT can't be given: \(socket)")
            }
            address = at
        } catch {
            log.error("no resident app-server: \(error.description, privacy: .public)")
            return error.localizedDescription
        }
        guard let app = installed else { return String(localized: "ChatGPT isn't installed on this Mac.") }
        // One that runs doesn't take the setting.
        for app in running { app.terminate() }
        for _ in 0..<100 where !running.isEmpty { try? await Task.sleep(for: .milliseconds(200)) }
        guard running.isEmpty else {
            return String(localized: "ChatGPT didn't quit. Quit it yourself, then try again.")
        }
        let configuration = NSWorkspace.OpenConfiguration()
        configuration.environment = [CodexSharing.variable: address]
        do {
            _ = try await NSWorkspace.shared.openApplication(at: app, configuration: configuration)
            return nil
        } catch {
            log.error("cannot open ChatGPT: \(error.localizedDescription, privacy: .public)")
            return error.localizedDescription
        }
    }
}
