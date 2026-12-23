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

    /// How a terminal runs the bundled `denrei`: by its name where a link to it is in one of
    /// the usual directories, else by its path.
    static func word(helper: URL) -> String {
        let bundled = helper.resolvingSymlinksInPath().path
        let links = [defaultDirectory, URL(filePath: "/opt/homebrew/bin"), URL(filePath: "/usr/local/bin")]
        return links.contains { $0.appending(path: "denrei").resolvingSymlinksInPath().path == bundled } ? "denrei" : helper.path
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
                "denrei for Mac links denrei into \(display(defaultDirectory)), so that you can use it in a terminal.")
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
                        "There is already \(ToolLink.noun(kind)) named denrei in \(display(directory)), and it isn't a link. denrei for Mac leaves it alone: move or rename it, then try again, or choose another folder."))
            return
        } catch {
            Alerts.show(String(localized: "denrei couldn't be installed"), error.localizedDescription)
            return
        }
        Task {
            let path = await loginShellPath()
            report(directory: directory, onPath: path.map { onPath(directory, $0) })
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

    /// The PATH an interactive login shell of the user's sets up (apps started from the
    /// Finder get a minimal one). `nil` if the shell doesn't answer within a few seconds.
    static func loginShellPath() async -> String? {
        let shell = ProcessInfo.processInfo.environment["SHELL"].flatMap { $0.isEmpty ? nil : $0 } ?? "/bin/zsh"
        let marker = "__DENREI_PATH__"
        let p = Process()
        p.executableURL = URL(filePath: shell)
        p.arguments = ["-l", "-i", "-c", "printf '\\n\(marker)%s\\n' \"$PATH\""]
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
        try? await Task.sleep(for: .milliseconds(50))
        let text = String(decoding: collected.data, as: UTF8.self)
        return text.split(whereSeparator: \.isNewline)
            .last { $0.hasPrefix(marker) }
            .map { String($0.dropFirst(marker.count)) }
    }
}

/// Bytes from a pipe's handler thread.
private nonisolated final class Collected: Sendable {
    private let bytes = Mutex(Data())

    func append(_ d: Data) { bytes.withLock { $0.append(d) } }
    var data: Data { bytes.withLock { $0 } }
}
