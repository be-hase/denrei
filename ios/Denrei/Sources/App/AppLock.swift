import LocalAuthentication
import SwiftUI

/// Face ID (or the passcode) on open and after some time in the background, and for
/// approvals when that is turned on.
@MainActor
@Observable
final class AppLock {
    private(set) var locked: Bool
    /// On a clock that goes on while the device sleeps, and that setting the time doesn't move. It
    /// starts anew with the device, but so does the app, which is then locked.
    private var backgroundedAt: ContinuousClock.Instant?
    /// Counts the times the app left the foreground: what was confirmed before one isn't
    /// carried on after it.
    private(set) var departures = 0

    /// Asks the device's owner, with the reason shown.
    @ObservationIgnored private let asks: (String) async -> Bool
    @ObservationIgnored private let now: () -> ContinuousClock.Instant

    init(asks: @escaping (String) async -> Bool = AppLock.authenticate, now: @escaping () -> ContinuousClock.Instant = { .now }) {
        locked = Settings.shared.appLock
        self.asks = asks
        self.now = now
    }

    /// Whether the app is asking for Face ID: its prompt makes the app inactive.
    private(set) static var authenticating = false

    func didEnterBackground() {
        backgroundedAt = now()
        departures += 1
    }

    func willEnterForeground() {
        guard Settings.shared.appLock, let at = backgroundedAt else { return }
        if now() - at >= .seconds(Settings.shared.appLockAfterMinutes * 60) {
            locked = true
        }
        backgroundedAt = nil
    }

    func unlock() async {
        if await asks(String(localized: "Unlock Denrei")) {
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
                Text("Set a passcode on this device to unlock Denrei.")
                    .font(.footnote).foregroundStyle(.secondary).multilineTextAlignment(.center)
            }
            Button("Unlock") { Task { await lock.unlock() } }
                .buttonStyle(.borderedProminent)
        }
        .task { await lock.unlock() }
    }
}

/// Hides the app in the app switcher, which shows it as it was left: with the app lock on, a cover
/// over each window, sheets included, whenever that window isn't in front. Locked, the lock screen is
/// there in its place: over whatever is open, which can't be counted on to close.
@MainActor
final class SwitcherCover {
    private let lock: AppLock
    private var covers: [ObjectIdentifier: UIWindow] = [:]
    /// The lock screens, with the window that had the keyboard before.
    private var locks: [ObjectIdentifier: (window: UIWindow, before: UIWindow?)] = [:]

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
                self?.locks[ObjectIdentifier(scene)] = nil
            }
        }
    }

    private func window(_ scene: UIWindowScene, _ view: some View) -> UIWindow {
        let window = UIWindow(windowScene: scene)
        window.overrideUserInterfaceStyle = Settings.shared.appearance.style
        // Over alerts and the keyboard too.
        window.windowLevel = .alert + 1
        window.rootViewController = UIHostingController(rootView: view)
        return window
    }

    /// The lock screen over `scene` while the app is locked, and gone once it isn't.
    func showLock(over scene: UIWindowScene) {
        let id = ObjectIdentifier(scene)
        guard lock.locked, locks[id] == nil else { return }
        let window = window(scene, LockedView(lock: lock).frame(maxWidth: .infinity, maxHeight: .infinity).background(.background))
        window.accessibilityViewIsModal = true
        locks[id] = (window, scene.keyWindow)
        // The key window: nothing is typed into what is behind.
        window.makeKeyAndVisible()
        unlocks(scene)
    }

    private func unlocks(_ scene: UIWindowScene) {
        withObservationTracking { _ = lock.locked } onChange: { [weak self, weak scene] in
            Task { @MainActor in
                guard let self, let scene else { return }
                if self.lock.locked { return self.unlocks(scene) }
                guard let (window, before) = self.locks.removeValue(forKey: ObjectIdentifier(scene)) else { return }
                // Unlocked in another window: this one isn't in front, and stays hidden until it is.
                // Also while that other one still asks for Face ID.
                if scene.activationState != .foregroundActive { self.cover(scene) }
                window.isHidden = true
                before?.makeKey()
            }
        }
    }

    private func left(_ scene: UIWindowScene, background: Bool) {
        guard Self.hides(background: background, lock: Settings.shared.appLock, authenticating: AppLock.authenticating) else { return }
        cover(scene)
    }

    private func cover(_ scene: UIWindowScene) {
        guard covers[ObjectIdentifier(scene)] == nil, locks[ObjectIdentifier(scene)] == nil else { return }
        let window = window(scene, CoverView())
        // Shown without becoming the key window: the keyboard stays with what had it.
        window.isHidden = false
        covers[ObjectIdentifier(scene)] = window
    }

    private func uncover(_ scene: UIWindowScene) {
        // Locked first, when it is time, and drawn so: nothing shows in between.
        lock.willEnterForeground()
        showLock(over: scene)
        guard let window = covers.removeValue(forKey: ObjectIdentifier(scene)) else { return }
        Task { window.isHidden = true }
    }

    /// Face ID's own prompt, asked for by the app, doesn't hide what it is about.
    nonisolated static func hides(background: Bool, lock: Bool, authenticating: Bool) -> Bool {
        lock && (background || !authenticating)
    }
}

struct CoverView: View {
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
