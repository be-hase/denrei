import LocalAuthentication
import SwiftUI

/// Face ID (or the passcode) on open and after some time in the background, and for
/// approvals when that is turned on.
@MainActor
@Observable
final class AppLock {
    private(set) var locked: Bool
    private var backgroundedAt: Date?
    /// Counts the times the app left the foreground: what was confirmed before one isn't
    /// carried on after it.
    private(set) var departures = 0

    init() {
        locked = Settings.shared.appLock
    }

    /// Whether the app is asking for Face ID: its prompt makes the app inactive.
    private(set) static var authenticating = false

    func didEnterBackground() {
        backgroundedAt = .now
        departures += 1
    }

    func willEnterForeground() {
        guard Settings.shared.appLock, let at = backgroundedAt else { return }
        if Date.now.timeIntervalSince(at) >= Double(Settings.shared.appLockAfterMinutes) * 60 {
            locked = true
        }
        backgroundedAt = nil
    }

    func unlock() async {
        if await Self.authenticate(reason: String(localized: "Unlock denrei")) {
            locked = false
        }
    }

    /// Asks for Face ID before an approval, when the setting is on.
    static func confirmApproval() async -> Bool {
        guard Settings.shared.faceIDForApprovals else { return true }
        return await authenticate(reason: String(localized: "Confirm the approval"))
    }

    /// Whether the device can authenticate its owner (Face ID, Touch ID or the passcode).
    static var available: Bool {
        var error: NSError?
        return LAContext().canEvaluatePolicy(.deviceOwnerAuthentication, error: &error)
    }

    /// Fails closed: without a way to authenticate (no passcode set), the answer is no.
    static func authenticate(reason: String) async -> Bool {
        let context = LAContext()
        var error: NSError?
        guard context.canEvaluatePolicy(.deviceOwnerAuthentication, error: &error) else {
            return false
        }
        authenticating = true
        defer { authenticating = false }
        return (try? await context.evaluatePolicy(.deviceOwnerAuthentication,
                                                   localizedReason: reason)) ?? false
    }
}

struct LockedView: View {
    let lock: AppLock

    var body: some View {
        VStack(spacing: 16) {
            Image(systemName: "lock.fill").font(.largeTitle).foregroundStyle(.secondary)
            if !AppLock.available {
                Text("Set a passcode on this device to unlock denrei.")
                    .font(.footnote).foregroundStyle(.secondary).multilineTextAlignment(.center)
            }
            Button("Unlock") { Task { await lock.unlock() } }
                .buttonStyle(.borderedProminent)
        }
        .task { await lock.unlock() }
    }
}

/// Hides the app in the app switcher, which shows it as it was left: with the app lock on, a cover
/// over everything, sheets included, whenever the app isn't in front.
@MainActor
final class SwitcherCover {
    private var windows: [UIWindow] = []

    func scene(_ phase: ScenePhase) {
        guard Self.covers(phase, lock: Settings.shared.appLock, authenticating: AppLock.authenticating) else {
            return hide()
        }
        guard windows.isEmpty else { return }
        windows = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.map { scene in
            let window = UIWindow(windowScene: scene)
            // Over alerts and the keyboard too.
            window.windowLevel = .alert + 1
            window.rootViewController = UIHostingController(rootView: CoverView())
            // Shown without becoming the key window: the keyboard stays with what had it.
            window.isHidden = false
            return window
        }
    }

    private func hide() {
        for window in windows { window.isHidden = true }
        windows = []
    }

    /// Face ID's own prompt, asked for by the app, doesn't hide what it is about.
    nonisolated static func covers(_ phase: ScenePhase, lock: Bool, authenticating: Bool) -> Bool {
        switch phase {
        case .active: false
        case .inactive: lock && !authenticating
        default: lock
        }
    }
}

private struct CoverView: View {
    var body: some View {
        Image(systemName: "lock.fill")
            .font(.largeTitle)
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color(.systemBackground))
            .ignoresSafeArea()
            .accessibilityHidden(true)
    }
}
