import AppKit
import UniformTypeIdentifiers

/// The terminal apps a conversation from the iPhone can be opened in, and the one chosen in
/// Settings (docs/spec/08-setup-and-operations.md). Each takes a `.command` file, so opening one
/// needs no permission to control another app.
enum Terminals {
    struct App: Identifiable, Hashable {
        /// Its bundle identifier.
        let id: String
        let name: String
        let url: URL
    }

    /// Those known to run a `.command` file they are given: other apps that say they open
    /// such files (editors, mostly) show its text instead.
    private static let known = [
        "com.apple.Terminal", "com.googlecode.iterm2", "com.mitchellh.ghostty", "dev.warp.Warp-Stable",
        "net.kovidgoyal.kitty",
    ]
    private static let key = "terminal"

    /// The known ones installed here that say they open `.command` files.
    static var installed: [App] {
        guard let type = UTType(filenameExtension: "command") else { return [] }
        var seen = Set<String>()
        let apps = NSWorkspace.shared.urlsForApplications(toOpen: type).compactMap { url -> App? in
            guard let id = Bundle(url: url)?.bundleIdentifier, known.contains(id), seen.insert(id).inserted else { return nil }
            return App(id: id, name: name(url), url: url)
        }
        return apps.sorted { known.firstIndex(of: $0.id)! < known.firstIndex(of: $1.id)! }
    }

    /// The bundle identifier chosen; nil: the app macOS opens `.command` files with.
    static var chosen: String? {
        get { UserDefaults.standard.string(forKey: key) }
        set { UserDefaults.standard.set(newValue, forKey: key) }
    }

    /// The name of the app macOS opens `.command` files with.
    static var standardName: String? {
        UTType(filenameExtension: "command").flatMap(NSWorkspace.shared.urlForApplication(toOpen:)).map(name)
    }

    /// Opens the script `file` in the terminal chosen, or in macOS's own choice when none is,
    /// or it is gone.
    static func open(_ file: URL) async -> Bool {
        if let chosen, let app = installed.first(where: { $0.id == chosen }) {
            let opened = try? await NSWorkspace.shared.open([file], withApplicationAt: app.url, configuration: .init())
            if opened != nil { return true }
        }
        return NSWorkspace.shared.open(file)
    }

    private static func name(_ url: URL) -> String {
        FileManager.default.displayName(atPath: url.path).replacingOccurrences(of: ".app", with: "")
    }
}
