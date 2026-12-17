import DenreiKit
import Foundation

/// User settings, in the App Group's `UserDefaults` suite, which the extensions read too.
@MainActor
final class Settings {
    static let shared = Settings()

    private let defaults: UserDefaults

    init(defaults: UserDefaults = SharedPaths.defaults) {
        self.defaults = defaults
        // Settings from before the suite move over once.
        if defaults !== UserDefaults.standard, !defaults.bool(forKey: "movedToSuite") {
            for key in ["appLock", "appLockAfterMinutes", SharedPaths.faceIDForApprovals, "deviceName"] {
                if let value = UserDefaults.standard.object(forKey: key) { defaults.set(value, forKey: key) }
            }
            defaults.set(true, forKey: "movedToSuite")
        }
    }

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
        get { defaults.bool(forKey: SharedPaths.faceIDForApprovals) }
        set { defaults.set(newValue, forKey: SharedPaths.faceIDForApprovals) }
    }

    /// The notification preferences the user chose. `quiet` holds the hours; its UTC offset
    /// is the device's when they are sent (`prefsToSend`).
    var notificationPrefs: NotificationPrefs {
        get {
            defaults.data(forKey: "notificationPrefs").flatMap { try? JSONDecoder().decode(NotificationPrefs.self, from: $0) }
                ?? NotificationPrefs()
        }
        set { defaults.set(try? JSONEncoder().encode(newValue), forKey: "notificationPrefs") }
    }

    /// What goes to each Mac: the preferences, with quiet hours in the device's current
    /// UTC offset (none when they start and end at the same minute).
    func prefsToSend(timeZone: TimeZone = .current, at date: Date = .now) -> NotificationPrefs {
        var prefs = notificationPrefs
        if let q = prefs.quiet {
            prefs.quiet = q.start == q.end ? nil : .init(start: q.start, end: q.end, utcOffset: timeZone.secondsFromGMT(for: date))
        }
        return prefs
    }

    /// The preferences each Mac stored, by host id: they are sent again when they differ.
    func prefsSent(to host: String) -> NotificationPrefs? {
        (defaults.dictionary(forKey: "prefsSent")?[host] as? Data).flatMap { try? JSONDecoder().decode(NotificationPrefs.self, from: $0) }
    }

    func setPrefsSent(_ prefs: NotificationPrefs?, to host: String) {
        var all = defaults.dictionary(forKey: "prefsSent") ?? [:]
        all[host] = prefs.flatMap { try? JSONEncoder().encode($0) }
        defaults.set(all, forKey: "prefsSent")
    }

    /// The app has asked for permission to show notifications (after the first pairing).
    var askedForNotifications: Bool {
        get { defaults.bool(forKey: "askedForNotifications") }
        set { defaults.set(newValue, forKey: "askedForNotifications") }
    }

    // MARK: Images

    /// The long edge images are downscaled to before they are sent.
    var imageLongEdge: Int {
        get { defaults.object(forKey: "imageLongEdge") as? Int ?? ImagePreparation.defaultLongEdge }
        set { defaults.set(newValue, forKey: "imageLongEdge") }
    }

    var imageFormat: ImagePreparation.Format {
        get { defaults.string(forKey: "imageFormat").flatMap(ImagePreparation.Format.init) ?? .automatic }
        set { defaults.set(newValue.rawValue, forKey: "imageFormat") }
    }

    // MARK: Voice

    /// The language speech is recognized in.
    var voiceLanguage: VoiceLanguage {
        get { defaults.string(forKey: "voiceLanguage").flatMap(VoiceLanguage.init) ?? .automatic }
        set { defaults.set(newValue.rawValue, forKey: "voiceLanguage") }
    }

    /// Send what was dictated when recording stops, instead of putting it in the composer.
    var sendAfterDictation: Bool {
        get { defaults.bool(forKey: "sendAfterDictation") }
        set { defaults.set(newValue, forKey: "sendAfterDictation") }
    }

    /// Read final replies aloud while the session is open.
    var readRepliesAloud: Bool {
        get { defaults.bool(forKey: "readRepliesAloud") }
        set { defaults.set(newValue, forKey: "readRepliesAloud") }
    }

    /// With headphones, listen again after a reply was read.
    var handsFree: Bool {
        get { defaults.bool(forKey: "handsFree") }
        set { defaults.set(newValue, forKey: "handsFree") }
    }

    /// The device name sent when pairing.
    var deviceName: String {
        get { defaults.string(forKey: "deviceName") ?? "" }
        set { defaults.set(newValue, forKey: "deviceName") }
    }
}

/// The language voice input recognizes (docs/spec/07-ios-app.md#voice-input).
enum VoiceLanguage: String, CaseIterable {
    /// The keyboard's current language decides.
    case automatic
    case japanese = "ja-JP"
    case english = "en-US"
}
