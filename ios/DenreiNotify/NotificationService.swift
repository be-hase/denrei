import DenreiKit
import UserNotifications

/// The notification extension (docs/spec/07-ios-app.md#notifications): opens what a Mac's
/// notification says, on this device alone, and writes the text. When anything is missing (the
/// phone wasn't unlocked since it started) or doesn't open, the text it came with stays.
nonisolated final class NotificationService: UNNotificationServiceExtension {
    /// The events shown, in the extension's own container.
    private static let seen = SharedFile<NotifySeen>(
        url: URL.applicationSupportDirectory.appending(path: "denrei/seen.json"))

    override func didReceive(
        _ request: UNNotificationRequest, withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void
    ) {
        guard let content = request.content.mutableCopy() as? UNMutableNotificationContent else {
            contentHandler(request.content)
            return
        }
        let shown = NotifyShown.make(NotifyPayload(content.userInfo), keys: try? NotifyKeys.load()) {
            NotifySeen.take($0, in: Self.seen)
        }
        if let words = shown.words {
            content.title = words.title
            content.body = words.body
        }
        if !shown.sound {
            content.sound = nil
            // In the list only: it doesn't light up the screen.
            content.interruptionLevel = .passive
        }
        contentHandler(content)
    }
}
