@testable import DenreiKit
import SwiftUI
import Testing
import UIKit
@testable import Denrei

/// Draws what the scenarios of `protocol/scenarios` show, after every step, into the directory
/// `DENREI_PICTURES`, to be compared with the pictures of another version (`scripts/screens.py`);
/// without it, nothing is drawn. `DENREI_LOOK` is the language and the look: `ja` or
/// `en`, which only names the files (the tests run in it), then `light`, `dark` or `large` (an
/// accessibility text size). What is opened by tapping is drawn by `DenreiScreens`.
@Suite(.serialized) @MainActor
struct ScreensTests {
    nonisolated static let environment = ProcessInfo.processInfo.environment
    nonisolated static let out = environment["DENREI_PICTURES"].map { URL(fileURLWithPath: $0) }
    nonisolated static let look = environment["DENREI_LOOK"] ?? "en-light"

    @Test(.enabled(if: out != nil), arguments: ScenarioTests.names)
    func draws(_ name: String) async throws {
        var text = try String(contentsOf: ScenarioTests.directory.appending(path: name + ".json"), encoding: .utf8)
        // The app shows how long ago things were, by the real clock: all of them were 20 hours ago,
        // and some, so that it says the same while the pictures are drawn. (What the Mac tells of
        // itself shows for a day.)
        let at = Date.now.addingTimeInterval(-20 * 3600 - 20).unixMilliseconds
        text = text.replacing(/1765[0-9]{9}/, with: String(at)).replacing("\"{{now}}\"", with: String(at))
        let run = try ScenarioRun(text)
        let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.overrideUserInterfaceStyle = Self.look.hasSuffix("dark") ? .dark : .light
        window.makeKeyAndVisible()
        UIView.setAnimationsEnabled(false)
        defer {
            UIView.setAnimationsEnabled(true)
            window.isHidden = true
        }
        let model = try model(), lock = AppLock()
        model.demo([run.host])
        var last: [String: Data] = [:]
        try await run.play { n, step in
            let id = self.session(of: step).flatMap { run.host.sessions[$0] == nil ? nil : $0 }
            let of = id ?? "list"
            // Made anew each time: at its end, with no scroll there under way.
            let screen = NavigationStack {
                if let id, let session = run.host.sessions[id] {
                    SessionView(host: run.host, session: session)
                } else {
                    SessionsView(host: run.host)
                }
            }
            window.rootViewController = UIHostingController(
                rootView: screen.environment(model).environment(lock)
                    .environment(\._accessibilityReduceMotion, true)
                    .dynamicTypeSize(Self.look.hasSuffix("large") ? .accessibility3 : .large)
                    .transaction { $0.disablesAnimations = true })
            let picture = try await self.settled(window)
            guard last[of] != picture else { return }
            last[of] = picture
            let file = "\(name)-\(String(format: "%03d", n))-\(of.replacing(":", with: "-")).png"
            try picture.write(to: #require(Self.out).appending(path: "\(Self.look)-\(file)"))
        }
    }

    /// The session a step is about.
    private func session(of step: [String: JSONValue]) -> String? {
        if case .string(let s)? = step["s"] { return s }
        let message: JSONValue? = if case .string(let raw)? = step["mac"] {
            try? JSONDecoder().decode(JSONValue.self, from: Data(raw.utf8))
        } else {
            step["mac"]
        }
        guard case .object(let o)? = message, case .string(let s)? = o["s"] else { return nil }
        return s
    }

    /// The window's picture, once it stays the same.
    private func settled(_ window: UIWindow) async throws -> Data {
        var last: Data?
        for _ in 0..<20 {
            try await Task.sleep(for: .milliseconds(20))
            Self.still(window)
            let format = UIGraphicsImageRendererFormat()
            format.scale = 2
            format.preferredRange = .standard
            let picture = UIGraphicsImageRenderer(bounds: window.bounds, format: format).pngData { _ in
                window.drawHierarchy(in: window.bounds, afterScreenUpdates: true)
            }
            if picture == last { return picture }
            last = picture
        }
        Issue.record("it doesn't come to rest")
        return last!
    }

    /// Stops what turns under `view`, where it began.
    private static func still(_ view: UIView) {
        if let spinner = view as? UIActivityIndicatorView, spinner.isAnimating {
            spinner.hidesWhenStopped = false
            spinner.stopAnimating()
        }
        view.subviews.forEach(still)
    }

    private func model() throws -> AppModel {
        let directory = URL.temporaryDirectory.appending(path: "screens-\(UUID().uuidString)")
        return AppModel(
            store: HostStore(url: directory.appending(path: "hosts.json"), secrets: MemorySecrets()),
            outbox: Outbox(url: directory.appending(path: "outbox.json")), unpairings: Unpairings(secrets: MemorySecrets()),
            identity: { SoftwareDeviceKeys().deviceKeys }, open: FakeDevice.open)
    }
}
