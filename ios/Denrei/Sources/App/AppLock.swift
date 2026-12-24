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
/// over each window, sheets included, whenever that window isn't in front.
@MainActor
final class SwitcherCover {
    private let lock: AppLock
    private var covers: [ObjectIdentifier: UIWindow] = [:]

    init(lock: AppLock) {
        self.lock = lock
        // Each window by itself: on an iPad, one can go while another stays.
        for (name, front) in [
            (UIScene.willDeactivateNotification, false), (UIScene.didEnterBackgroundNotification, false),
            (UIScene.didActivateNotification, true),
        ] {
            let background = name == UIScene.didEnterBackgroundNotification
            NotificationCenter.default.addObserver(forName: name, object: nil, queue: nil) { [weak self] note in
                // UIKit posts these on the main thread.
                nonisolated(unsafe) let object = note.object
                MainActor.assumeIsolated {
                    guard let scene = object as? UIWindowScene else { return }
                    if front { self?.uncover(scene) } else { self?.left(scene, background: background) }
                }
            }
        }
        NotificationCenter.default.addObserver(forName: UIScene.didDisconnectNotification, object: nil, queue: nil) { [weak self] note in
            nonisolated(unsafe) let object = note.object
            MainActor.assumeIsolated {
                guard let scene = object as? UIScene else { return }
                self?.covers[ObjectIdentifier(scene)] = nil
            }
        }
    }

    private func left(_ scene: UIWindowScene, background: Bool) {
        guard Self.hides(background: background, lock: Settings.shared.appLock, authenticating: AppLock.authenticating),
              covers[ObjectIdentifier(scene)] == nil else { return }
        let window = UIWindow(windowScene: scene)
        // Over alerts and the keyboard too.
        window.windowLevel = .alert + 1
        window.rootViewController = UIHostingController(rootView: CoverView())
        // Shown without becoming the key window: the keyboard stays with what had it.
        window.isHidden = false
        covers[ObjectIdentifier(scene)] = window
    }

    private func uncover(_ scene: UIWindowScene) {
        guard let window = covers.removeValue(forKey: ObjectIdentifier(scene)) else { return }
        // Locked first, when it is time, and drawn so: nothing shows in between.
        lock.willEnterForeground()
        Task { window.isHidden = true }
    }

    /// Face ID's own prompt, asked for by the app, doesn't hide what it is about.
    nonisolated static func hides(background: Bool, lock: Bool, authenticating: Bool) -> Bool {
        lock && (background || !authenticating)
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
