import LocalAuthentication
import SwiftUI

/// Face ID (or the passcode) on open and after some time in the background, and for
/// approvals when that is turned on.
@MainActor
@Observable
final class AppLock {
    private(set) var locked: Bool
    private var backgroundedAt: Date?

    init() {
        locked = Settings.shared.appLock
    }

    func didEnterBackground() {
        backgroundedAt = .now
    }

    func willEnterForeground() {
        guard Settings.shared.appLock, let at = backgroundedAt else { return }
        if Date.now.timeIntervalSince(at) >= Double(Settings.shared.appLockAfterMinutes) * 60 {
            locked = true
        }
        backgroundedAt = nil
    }

    func unlock() async {
        if await Self.authenticate(reason: String(localized: "Unlock rca")) {
            locked = false
        }
    }

    /// Asks for Face ID before an approval, when the setting is on.
    static func confirmApproval() async -> Bool {
        guard Settings.shared.faceIDForApprovals else { return true }
        return await authenticate(reason: String(localized: "Confirm the approval"))
    }

    static func authenticate(reason: String) async -> Bool {
        let context = LAContext()
        var error: NSError?
        guard context.canEvaluatePolicy(.deviceOwnerAuthentication, error: &error) else {
            // No passcode set: nothing to check against.
            return true
        }
        return (try? await context.evaluatePolicy(.deviceOwnerAuthentication,
                                                   localizedReason: reason)) ?? false
    }
}

struct LockedView: View {
    let lock: AppLock

    var body: some View {
        VStack(spacing: 16) {
            Image(systemName: "lock.fill").font(.largeTitle).foregroundStyle(.secondary)
            Button("Unlock") { Task { await lock.unlock() } }
                .buttonStyle(.borderedProminent)
        }
        .task { await lock.unlock() }
    }
}
