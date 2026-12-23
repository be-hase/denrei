import DenreiControl
import Foundation
import UserNotifications

/// Tells the user at the Mac that a conversation open in a terminal here went on on a device:
/// the daemon closed Claude Code there for it, and nothing in the terminal says why.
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
        content.title = String(localized: "Continued on \(c.device)")
        content.subtitle = c.title ?? ""
        content.body = String(localized: "It was closed in the terminal, which shows the command that opens it again.")
        return content
    }
}
