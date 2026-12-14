import Foundation

/// User settings, in `UserDefaults`. (Moves to the App Group suite with the extensions.)
@MainActor
final class Settings {
    static let shared = Settings()

    private let defaults = UserDefaults.standard

    var appLock: Bool {
        get { defaults.bool(forKey: "appLock") }
        set { defaults.set(newValue, forKey: "appLock") }
    }

    /// Minutes in the background before the app locks again.
    var appLockAfterMinutes: Int {
        get { defaults.object(forKey: "appLockAfterMinutes") as? Int ?? 5 }
        set { defaults.set(newValue, forKey: "appLockAfterMinutes") }
    }

    var faceIDForApprovals: Bool {
        get { defaults.bool(forKey: "faceIDForApprovals") }
        set { defaults.set(newValue, forKey: "faceIDForApprovals") }
    }

    /// The device name sent when pairing.
    var deviceName: String {
        get { defaults.string(forKey: "deviceName") ?? "" }
        set { defaults.set(newValue, forKey: "deviceName") }
    }
}
