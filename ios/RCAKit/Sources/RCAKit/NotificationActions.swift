#if canImport(UserNotifications)
import UserNotifications

// The notification categories and actions (docs/spec/08-notifications.md#actions), shared by
// the app, which registers them, and the Content Extension, which sets an approval's own.

extension AlertAction {
    /// The action as iOS shows it. Everything that acts needs the device unlocked.
    public var notificationAction: UNNotificationAction {
        switch self {
        case .allow:
            UNNotificationAction(identifier: rawValue, title: String(localized: "Allow"), options: [.authenticationRequired])
        case .allowSession:
            UNNotificationAction(
                identifier: rawValue, title: String(localized: "Allow for This Session"), options: [.authenticationRequired])
        case .deny:
            UNNotificationAction(
                identifier: rawValue, title: String(localized: "Deny"), options: [.authenticationRequired, .destructive])
        case .reply:
            UNTextInputNotificationAction(
                identifier: rawValue, title: String(localized: "Reply"), options: [.authenticationRequired],
                textInputButtonTitle: String(localized: "Send"), textInputPlaceholder: String(localized: "Instruction"))
        case .stop:
            UNNotificationAction(
                identifier: rawValue, title: String(localized: "Stop"), options: [.authenticationRequired, .destructive])
        case .open:
            UNNotificationAction(identifier: rawValue, title: String(localized: "Open"), options: [.foreground])
        }
    }
}

extension AlertCategory {
    /// Every category the app registers. An approval's own actions are set by the Content
    /// Extension next to its verified input, so its category registers none.
    public static var all: Set<UNNotificationCategory> {
        func category(_ id: String, _ actions: [AlertAction]) -> UNNotificationCategory {
            UNNotificationCategory(
                identifier: id, actions: actions.map(\.notificationAction), intentIdentifiers: [],
                options: [.hiddenPreviewsShowTitle])
        }
        return [
            category(approval, []),
            category(approvalOpen, [.open]),
            category(turn, [.reply]),
            category(question, [.reply]),
            category(turnRunning, [.reply, .stop]),
            category(questionRunning, [.reply, .stop]),
            category(problem, [.open]),
        ]
    }
}
#endif
