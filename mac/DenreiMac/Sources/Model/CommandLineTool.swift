import AppKit
import DenreiControl
import Foundation
import Synchronization

/// Installs the command-line tool: a symbolic link to the bundled `denrei`, in `~/.local/bin`
/// or a directory the user picks.
enum CommandLineTool {
    static var defaultDirectory: URL {
        FileManager.default.homeDirectoryForCurrentUser.appending(
            path: ".local/bin", directoryHint: .isDirectory)
    }

    /// Whether the question is open, so a second choice of the menu item doesn't ask twice.
    private static var asking = false

    static func install(helper: URL) async {
        guard !asking else { return }
        asking = true
        defer { asking = false }
        guard FileManager.default.isExecutableFile(atPath: helper.path) else {
            Alerts.show(
                String(localized: "This build has no bundled denrei"),
                String(localized: "Build the daemon and then the app again; see mac/README.md."))
            return
        }
        let directory: URL
        switch await Alerts.present(question()) {
        case .alertFirstButtonReturn:
            directory = defaultDirectory
        case .alertThirdButtonReturn:
            let panel = NSOpenPanel()
            panel.canChooseFiles = false
            panel.canChooseDirectories = true
            panel.canCreateDirectories = true
            panel.allowsMultipleSelection = false
            panel.prompt = String(localized: "Install Here")
            panel.message = String(localized: "Choose a folder on your PATH for denrei.")
            panel.directoryURL = FileManager.default.homeDirectoryForCurrentUser
            guard let url = await Alerts.choose(panel) else { return }
            directory = url
        default:
            return
        }
        link(helper: helper, in: directory)
    }

    static func question() -> NSAlert {
        let alert = NSAlert()
        alert.messageText = String(localized: "Install the denrei command-line tool?")
        alert.informativeText = String(
            localized:
                "This makes a link to denrei in \(display(defaultDirectory)), so that you can use it in a terminal.")
        alert.addButton(withTitle: String(localized: "Install"))
        alert.addButton(withTitle: String(localized: "Cancel"))
        alert.addButton(withTitle: String(localized: "Choose Another Folder…"))
        return alert
    }

    private static func link(helper: URL, in directory: URL) {
        do throws(ToolLink.Failure) {
            // Only a link already named denrei is replaced; nothing else is ever removed.
            try ToolLink.install(target: helper, at: directory.appending(path: "denrei"))
        } catch .occupied(let kind) {
            Alerts.show(
                String(localized: "denrei couldn't be installed"),
                String(
                    localized:
                        "There is already \(ToolLink.noun(kind)) named denrei in \(display(directory)), and it isn't a link. denrei leaves it alone: move or rename it, then try again, or choose another folder."))
            return
        } catch {
            Alerts.show(String(localized: "denrei couldn't be installed"), error.localizedDescription)
            return
        }
        Task {
            let path = await loginShell()?.path
            report(directory: directory, onPath: path.map { onPath(directory, $0) })
        }
    }

    /// Repairs the link of an app that was named denrei for Mac.app and that Homebrew replaced
    /// with this one, in `~/.local/bin` and the folders on the user's PATH.
    static func followRename(helper: URL, path: String?) {
        let onPath = (path ?? "").split(separator: ":").map {
            URL(filePath: (String($0) as NSString).expandingTildeInPath, directoryHint: .isDirectory)
        }
        let links = ([defaultDirectory] + onPath).map { $0.appending(path: "denrei") }
        // Off the main thread: a folder on the PATH may be on a slow network volume.
        Task.detached(priority: .utility) {
            for link in links {
                // One that can't be changed stays as it is: the menu item can install it again.
                _ = try? ToolLink.follow(formerName: "denrei for Mac.app", target: helper, at: link)
            }
        }
    }

    private static func report(directory: URL, onPath: Bool?) {
        var detail = String(localized: "\(display(directory))/denrei links to the denrei inside this app.")
        if onPath == false {
            let quoted = display(directory).replacing("~", with: "$HOME")
            detail += "\n\n"
                + String(
                    localized:
                        "\(display(directory)) isn't on your shell's PATH. To run denrei in a terminal, add this line to your shell profile (for example ~/.zprofile):\n\nexport PATH=\"\(quoted):$PATH\"")
        }
        Alerts.show(String(localized: "denrei is installed"), detail, style: .informational)
    }

    static func onPath(_ directory: URL, _ path: String) -> Bool {
        let target = directory.standardizedFileURL.resolvingSymlinksInPath().path
        return path.split(separator: ":").contains { entry in
            let expanded = (String(entry) as NSString).expandingTildeInPath
            return URL(filePath: expanded).standardizedFileURL.resolvingSymlinksInPath().path == target
        }
    }

    /// `~/...` for paths in the home directory.
    static func display(_ url: URL) -> String {
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        let path = url.path(percentEncoded: false).replacing(/\/$/, with: "")
        return path.hasPrefix(home) ? "~" + path.dropFirst(home.count) : path
    }

    /// The variables an interactive login shell of the user's sets up (apps started from the
    /// Finder lack them). `nil` if the shell doesn't answer within a few seconds.
    static func loginShell() async -> ShellEnvironment? {
        let shell = ProcessInfo.processInfo.environment["SHELL"].flatMap { $0.isEmpty ? nil : $0 } ?? "/bin/zsh"
        let p = Process()
        p.executableURL = URL(filePath: shell)
        p.arguments = ["-l", "-i", "-c", ShellEnvironment.command]
        p.environment = ShellEnvironment.clean(ProcessInfo.processInfo.environment)
        p.standardInput = FileHandle.nullDevice
        let out = Pipe()
        p.standardOutput = out
        p.standardError = FileHandle.nullDevice
        // Collected as it comes: a job the profile leaves in the background can hold the
        // pipe open after the shell exits.
        let collected = Collected()
        out.fileHandleForReading.readabilityHandler = { handle in
            collected.append(handle.availableData)
        }
        defer { out.fileHandleForReading.readabilityHandler = nil }
        do {
            try p.run()
        } catch {
            return nil
        }
        let deadline = ContinuousClock.now + .seconds(5)
        while p.isRunning, ContinuousClock.now < deadline {
            try? await Task.sleep(for: .milliseconds(50))
        }
        if p.isRunning {
            let pid = p.processIdentifier
            p.terminate()
            try? await Task.sleep(for: .milliseconds(500))
            if p.isRunning { kill(pid, SIGKILL) }
            return nil
        }
        // What it wrote last may still be on its way.
        for _ in 0..<20 {
            if let said = ShellEnvironment(output: collected.data) { return said }
            try? await Task.sleep(for: .milliseconds(50))
        }
        return nil
    }
}

/// Bytes from a pipe's handler thread.
private nonisolated final class Collected: Sendable {
    private let bytes = Mutex(Data())

    /// The end is kept: a profile may print without end, and what is looked for comes last.
    func append(_ d: Data) {
        bytes.withLock {
            $0.append(d)
            if $0.count > 4 << 20 { $0 = Data($0.suffix(2 << 20)) }
        }
    }
    var data: Data { bytes.withLock { $0 } }
}
