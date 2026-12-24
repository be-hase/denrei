import DenreiControl
import Foundation
import UserNotifications

/// Tells the user at the Mac what a terminal here doesn't say: that a conversation open in it went
/// on on a device, for which the daemon closed Claude Code there; or that one just opened in it
/// lacks the turn that still runs from a device.
@MainActor final class ContinuedNotices {
    private var told: Set<String> = []

    /// Those of `status` not told yet.
    func fresh(in status: DaemonStatus) -> [DaemonStatus.Continued] {
        status.continued.filter { told.insert($0.id).inserted }
    }

    /// Posts a notification for each. macOS asks once whether the app may, when there is a
    /// first one to show.
    func tell(_ status: DaemonStatus) {
        let new = fresh(in: status)
        guard !new.isEmpty else { return }
        Task {
            let center = UNUserNotificationCenter.current()
            guard (try? await center.requestAuthorization(options: [.alert])) == true else { return }
            for c in new {
                try? await center.add(UNNotificationRequest(identifier: c.id, content: Self.content(c), trigger: nil))
            }
        }
    }

    static func content(_ c: DaemonStatus.Continued) -> UNMutableNotificationContent {
        let content = UNMutableNotificationContent()
        content.subtitle = c.title ?? ""
        if c.opened {
            content.title = String(localized: "A turn from \(c.device) is still running")
            content.body = String(localized: "The terminal doesn't have it. To go on here, close the conversation there once the turn has ended, and open it again.")
            return content
        }
        content.title = String(localized: "Continued on \(c.device)")
        content.body = String(localized: "It was closed in the terminal, which shows the command that opens it again.")
        return content
    }
}
