import DenreiKit
import Foundation
import UserNotifications

/// Opens each alert from a paired Mac, checks it, and shows its text with the actions it
/// allows (docs/spec/08-notifications.md#alert-payloads). Whatever doesn't check out keeps
/// the gateway's generic text, with no actions.
final class NotificationService: UNNotificationServiceExtension {
    /// The handler and the content as delivered, until one of them is used: by the end of
    /// `didReceive` or, if time runs out first, by `serviceExtensionTimeWillExpire`.
    private let lock = NSLock()
    private var pending: (handler: (UNNotificationContent) -> Void, original: UNNotificationContent)?

    override func didReceive(
        _ request: UNNotificationRequest, withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void
    ) {
        lock.withLock { pending = (contentHandler, request.content) }
        let records = AlertRecords(directory: SharedPaths.alerts)
        let receiver = AlertReceiver(
            hosts: SharedPaths.pairedHosts(), deviceID: SharedPaths.deviceID, box: try? DeviceBox.load(),
            records: records, seen: SeenAlerts(url: SharedPaths.seenAlerts),
            approvalsOpenApp: SharedPaths.defaults.bool(forKey: SharedPaths.faceIDForApprovals))
        // Handed over from within: a session's approval alerts are ordered under a lock.
        var line = ""
        receiver.receive(request.content.userInfo) { line = show($0, request) }
        SharedPaths.log(line)
        // Old records go after the notification is handed over, now and then.
        records.pruneNow(now: unixNow())
    }

    /// Hands the notification over; returns the line to log, once out of the lock.
    private func show(_ outcome: AlertReceiver.Outcome, _ request: UNNotificationRequest) -> String {
        guard let content = request.content.mutableCopy() as? UNMutableNotificationContent else {
            finish(request.content)
            return "notification: as delivered"
        }
        content.userInfo[AlertRecords.shownKey] = nil
        // Only text from the verified alert is shown next to its actions.
        content.subtitle = ""
        let line: String
        switch outcome {
        case .alert(let p, let key):
            content.title = p.title
            content.body = p.body
            if let thread = p.thread { content.threadIdentifier = thread }
            content.categoryIdentifier = p.category ?? ""
            switch p.level {
            case .passive?: content.interruptionLevel = .passive
            case .timeSensitive?: content.interruptionLevel = .timeSensitive
            case .active?, nil: content.interruptionLevel = .active
            }
            content.sound = p.sound ? .default : nil
            content.userInfo[AlertRecords.shownKey] = true
            line = "notification: \(p.category ?? "no actions") \(key.prefix(8))"
        case .signaling:
            // The Mac's answer to an internet attempt, which the app handles: shown only if
            // the app went to the background meanwhile.
            content.title = "denrei"
            content.body = String(localized: "Open denrei to connect")
            line = "notification: signaling"
        case .generic(let why):
            line = "notification: generic text (\(why))"
            // The gateway's fixed text, in the app's language; nothing else is touched.
            if let body = Self.genericBody(content) { content.body = body }
            content.categoryIdentifier = ""
        }
        finish(content)
        return line
    }

    override func serviceExtensionTimeWillExpire() {
        guard let original = lock.withLock({ pending?.original }) else { return }
        finish(Self.generic(original))
        SharedPaths.log("notification: generic text (out of time)")
    }

    /// The content as delivered, with the gateway's fixed text in the app's language.
    private static func generic(_ original: UNNotificationContent) -> UNNotificationContent {
        guard let content = original.mutableCopy() as? UNMutableNotificationContent else { return original }
        if let body = genericBody(content) { content.body = body }
        return content
    }

    /// One of the gateway's fixed bodies in the app's language; `nil` for any other text.
    /// Read as sent (its `loc-key`, else its body): iOS may have localized the body already.
    private static func genericBody(_ content: UNNotificationContent) -> String? {
        let alert = (content.userInfo["aps"] as? [AnyHashable: Any])?["alert"] as? [AnyHashable: Any]
        return switch alert?["loc-key"] as? String ?? alert?["body"] as? String ?? content.body {
        case AlertPresentation.gatewayBody: AlertPresentation.generic.body
        case AlertPresentation.gatewaySignalingBody: String(localized: "Open denrei to connect")
        default: nil
        }
    }

    private func finish(_ content: UNNotificationContent) {
        guard let handler = lock.withLock({ pending.take()?.handler }) else { return }
        handler(content)
    }
}
