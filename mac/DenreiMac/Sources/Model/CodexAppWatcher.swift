import AppKit

/// Notices the user turning to the ChatGPT app, in which the Codex app is. It can't open a conversation
/// that denrei has open for a device, so the daemon is told to let go of the idle ones
/// (docs/spec/02-agent-adapters.md#given-back-to-the-app).
///
/// The app in front alone says little: it may be left there while the user is out with the
/// iPhone. So it is the app coming to the front, and then input while it is there. How long ago the
/// last input was is all that is read, which needs no permission.
@MainActor
final class CodexAppWatcher {
    static let bundleID = "com.openai.codex"
    /// How often input is looked for while the app is in front, and how often it is told at most.
    private static let every: Duration = .seconds(2)
    private static let atMost: Duration = .seconds(5)

    private let used: @MainActor () -> Void
    private var observer: (any NSObjectProtocol)?
    private var looking: Task<Void, Never>?

    init(used: @escaping @MainActor () -> Void) { self.used = used }

    func start() {
        guard observer == nil else { return }
        observer = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: .main
        ) { [weak self] note in
            let app = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication
            let id = app?.bundleIdentifier
            MainActor.assumeIsolated { self?.activated(id) }
        }
        activated(NSWorkspace.shared.frontmostApplication?.bundleIdentifier)
    }

    func activated(_ bundleID: String?) {
        looking?.cancel()
        looking = nil
        guard bundleID == Self.bundleID else { return }
        used()
        looking = Task { [weak self] in
            var told = ContinuousClock.now
            while !Task.isCancelled {
                try? await Task.sleep(for: Self.every)
                guard !Task.isCancelled, let self else { return }
                guard Self.sinceInput() < 2, told.duration(to: .now) >= Self.atMost else { continue }
                told = .now
                self.used()
            }
        }
    }

    /// Seconds since the last key, click or move of the pointer.
    private static func sinceInput() -> Double {
        // Any event at all (`kCGAnyInputEventType`), which has no name in Swift.
        guard let any = CGEventType(rawValue: ~0) else { return .infinity }
        return CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: any)
    }
}
