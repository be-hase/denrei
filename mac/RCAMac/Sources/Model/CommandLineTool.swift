import AppKit
import Foundation
import Synchronization

/// Installs the command-line tool: a symbolic link to the bundled `rca`, in `~/.local/bin`
/// or a directory the user picks.
enum CommandLineTool {
    static var defaultDirectory: URL {
        FileManager.default.homeDirectoryForCurrentUser.appending(
            path: ".local/bin", directoryHint: .isDirectory)
    }

    static func install(helper: URL) {
        guard FileManager.default.isExecutableFile(atPath: helper.path) else {
            Alerts.show(
                String(localized: "This build has no bundled rca"),
                String(localized: "Build the daemon and then the app again; see mac/README.md."))
            return
        }
        let alert = NSAlert()
        alert.messageText = String(localized: "Install the rca command-line tool?")
        alert.informativeText = String(
            localized:
                "RCA for Mac links rca into \(display(defaultDirectory)). The agents' plugins and your terminal use it.")
        alert.addButton(withTitle: String(localized: "Install"))
        alert.addButton(withTitle: String(localized: "Cancel"))
        alert.addButton(withTitle: String(localized: "Choose Another Folder…"))
        NSApp.activate()
        let directory: URL
        switch alert.runModal() {
        case .alertFirstButtonReturn:
            directory = defaultDirectory
        case .alertThirdButtonReturn:
            let panel = NSOpenPanel()
            panel.canChooseFiles = false
            panel.canChooseDirectories = true
            panel.canCreateDirectories = true
            panel.allowsMultipleSelection = false
            panel.prompt = String(localized: "Install Here")
            panel.message = String(localized: "Choose a folder on your PATH for rca.")
            panel.directoryURL = FileManager.default.homeDirectoryForCurrentUser
            guard panel.runModal() == .OK, let url = panel.url else { return }
            directory = url
        default:
            return
        }
        link(helper: helper, in: directory)
    }

    private static func link(helper: URL, in directory: URL) {
        let fm = FileManager.default
        let link = directory.appending(path: "rca")
        do {
            try fm.createDirectory(at: directory, withIntermediateDirectories: true)
            if let attrs = try? fm.attributesOfItem(atPath: link.path) {
                if attrs[.type] as? FileAttributeType != .typeSymbolicLink {
                    let replace = NSAlert()
                    replace.messageText = String(localized: "Replace the rca in \(display(directory))?")
                    replace.informativeText = String(
                        localized: "There is already a file named rca there that isn't a link to this app.")
                    replace.addButton(withTitle: String(localized: "Replace"))
                    replace.addButton(withTitle: String(localized: "Cancel"))
                    guard replace.runModal() == .alertFirstButtonReturn else { return }
                }
                try fm.removeItem(at: link)
            }
            try fm.createSymbolicLink(at: link, withDestinationURL: helper)
        } catch {
            Alerts.show(String(localized: "rca couldn't be installed"), error.localizedDescription)
            return
        }
        Task {
            let path = await loginShellPath()
            report(directory: directory, onPath: path.map { onPath(directory, $0) })
        }
    }

    private static func report(directory: URL, onPath: Bool?) {
        var detail = String(localized: "\(display(directory))/rca links to the rca inside this app.")
        if onPath == false {
            let quoted = display(directory).replacing("~", with: "$HOME")
            detail += "\n\n"
                + String(
                    localized:
                        "\(display(directory)) isn't on your shell's PATH. To run rca in a terminal, add this line to your shell profile (for example ~/.zprofile):\n\nexport PATH=\"\(quoted):$PATH\"")
        }
        if directory.standardizedFileURL != defaultDirectory.standardizedFileURL {
            detail += "\n\n"
                + String(
                    localized:
                        "The plugins look for rca on PATH and in the usual install directories, such as ~/.local/bin and /opt/homebrew/bin.")
        }
        Alerts.show(String(localized: "rca is installed"), detail, style: .informational)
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
        let marker = "__RCA_PATH__"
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
