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
            let warned = !running.isEmpty
            guard await Alerts.present(question(running: warned)) == .alertFirstButtonReturn else { return }
            if let failure = await open(client: client, warned: warned) {
                Alerts.show(String(localized: "The ChatGPT app doesn't share Codex's conversations"), failure)
            }
        }
    }

    static func question(running: Bool) -> NSAlert {
        let alert = NSAlert()
        alert.alertStyle = .informational
        alert.messageText = String(localized: "Open the same Codex conversations in the ChatGPT app too?")
        let what = String(localized: "One conversation can then be open in the ChatGPT app, in a terminal and on your devices at the same time.")
        let restart = String(localized: "The app quits and opens again. What Codex is doing in it stops.")
        let limits = String(localized: "This lasts until you quit the app. It isn't an official setting, so an update of the app may end it.")
        alert.informativeText = [running ? what + "\n\n" + restart : what, limits].joined(separator: "\n\n")
        alert.addButton(withTitle: running ? String(localized: "Reopen ChatGPT") : String(localized: "Open ChatGPT"))
        alert.addButton(withTitle: String(localized: "Cancel"))
        return alert
    }

    private static var running: [NSRunningApplication] {
        NSRunningApplication.runningApplications(withBundleIdentifier: bundleID).filter { !$0.isTerminated }
    }

    /// Why it doesn't share them; nil once it is open. `warned`: the user knows that it quits.
    private static func open(client: ControlClient, warned: Bool) async -> String? {
        // First, so that the app is left alone when this can't work.
        let address: String
        do throws(ControlError) {
            let socket = try await client.residentCodex()
            guard let at = CodexSharing.address(socket: socket) else {
                return String(localized: "The path of Codex's folder has a space or another character the app can't be given: \(socket)")
            }
            address = at
        } catch {
            log.error("no resident app-server: \(error.description, privacy: .public)")
            return String(localized: "Codex couldn't be started. Check that the codex command is installed and up to date. (\(error.localizedDescription))")
        }
        // Opened since it was asked about.
        if !warned, !running.isEmpty,
           await Alerts.present(question(running: true)) != .alertFirstButtonReturn { return nil }
        // The copy that runs, when there are several.
        guard let app = running.first?.bundleURL ?? installed else {
            return String(localized: "The ChatGPT app isn't installed on this Mac.")
        }
        // One that runs doesn't take the setting.
        for app in running { app.terminate() }
        for _ in 0..<100 where !running.isEmpty { try? await Task.sleep(for: .milliseconds(200)) }
        guard running.isEmpty else {
            return String(localized: "The ChatGPT app didn't quit. Quit it yourself, then try again.")
        }
        let configuration = NSWorkspace.OpenConfiguration()
        configuration.environment = [CodexSharing.variable: address]
        do {
            _ = try await NSWorkspace.shared.openApplication(at: app, configuration: configuration)
            return nil
        } catch {
            log.error("cannot open the ChatGPT app: \(error.localizedDescription, privacy: .public)")
            // Not left closed, if it can be helped.
            let opened = try? await NSWorkspace.shared.openApplication(at: app, configuration: .init())
            return opened == nil
                ? String(localized: "The app couldn't be opened again. Open it yourself. (\(error.localizedDescription))")
                : String(localized: "It was opened as usual instead. (\(error.localizedDescription))")
        }
    }
}
