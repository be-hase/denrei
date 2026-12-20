import DenreiKit
import Foundation
import UserNotifications

/// Notifications on the app's side (docs/spec/08-notifications.md): the categories, the
/// permission, and the actions taken on alerts, which go to the Mac as sealed pushes through
/// the device outbox.
@MainActor
@Observable
final class Notifier {
    /// Whether the app may show notifications, as last read.
    private(set) var authorization: UNAuthorizationStatus = .notDetermined
    /// Ask for the permission now: a Mac was paired, and the app hasn't asked yet.
    var askForPermission = false

    let outbox: Outbox
    private let records: AlertRecords
    private let center: UNUserNotificationCenter?

    init(
        outbox: Outbox = Outbox(url: SharedPaths.outbox), records: AlertRecords = AlertRecords(directory: SharedPaths.alerts),
        center: UNUserNotificationCenter? = .current()
    ) {
        self.outbox = outbox
        self.records = records
        self.center = center
    }

    /// At launch: the categories (their actions), and the permission as it stands.
    func start() {
        center?.setNotificationCategories(AlertCategory.all)
        let records = records
        Task.detached(priority: .utility) { records.prune(now: unixNow()) }
        Task { await refresh() }
    }

    func refresh() async {
        guard let center else { return }
        authorization = await center.notificationSettings().authorizationStatus
    }

    /// After the first pairing, once.
    func paired() {
        guard !Settings.shared.askedForNotifications else { return }
        askForPermission = true
    }

    /// Asks iOS for the permission (the user chose to, after the explanation).
    func requestPermission() async {
        Settings.shared.askedForNotifications = true
        askForPermission = false
        guard let center else { return }
        do {
            _ = try await center.requestAuthorization(options: [.alert, .sound, .badge])
        } catch {
            Log.shared.add("notifications: cannot ask for permission: \(error)")
        }
        await refresh()
    }

    func declined() {
        Settings.shared.askedForNotifications = true
        askForPermission = false
    }

    // MARK: Actions

    /// Takes `action` on the notification `content`: from the verified record of its sealed
    /// payload, never from what it says, and only if it shows what the extension set from
    /// that record (a notification the extension didn't handle may carry a verified payload
    /// under other text). A command that couldn't go out stays in the outbox, and the user
    /// is told.
    func perform(_ action: AlertAction, content: UNNotificationContent, text: String?, model: AppModel) async {
        let record = AlertRecords.key(userInfo: content.userInfo).flatMap(records.get)
        guard let record else {
            Log.shared.add("notification action: nothing verified to act on")
            return
        }
        guard record.isShown(title: content.title, subtitle: content.subtitle, body: content.body) else {
            Log.shared.add("notification action: the notification doesn't show what was verified")
            return
        }
        // Face ID for approvals may have been turned on after the notification showed its
        // buttons: then nothing is sent, and the request is answered in the app.
        if action.decides, SharedPaths.defaults.bool(forKey: SharedPaths.faceIDForApprovals) {
            Log.shared.add("notification action: approvals need Face ID; not sent")
            await tell(String(localized: "Not sent: approvals are answered in denrei, with Face ID. Tap to open the request."),
                       id: UUIDv7.make(), opening: record)
            return
        }
        guard let keys = try? model.deviceKeys(), let post = model.push.actionPost else {
            Log.shared.add("notification action: no device keys or gateway")
            await tell(String(localized: "Not sent — open denrei to retry"), id: UUIDv7.make())
            return
        }
        let sender = ActionSender(outbox: outbox, records: records, post: post)
        let outcome = await sender.act(action, record: record, text: text, host: model.host(record.host)?.host, keys: keys)
        switch outcome {
        case .sent(let id):
            Log.shared.add("notification action: \(action.rawValue) sent (\(id.suffix(6)))")
            // Connected to read its result, if the app is in the foreground.
            model.want(record.host)
            model.host(record.host)?.flushOutbox()
        case .notSent(let id, let why):
            Log.shared.add("notification action: \(action.rawValue) not sent: \(why)")
            model.want(record.host)
            guard waits(id), !sendsNow(id, record.host, model) else { return }
            await tell(String(localized: "Not sent — open denrei to retry"), id: id)
        case .notKept(let why):
            Log.shared.add("notification action: \(action.rawValue) not kept: \(why)")
            await tell(String(localized: "Not sent: the outbox can't take it. Open denrei to send it there."),
                       id: UUIDv7.make(), opening: record)
        case .tooLarge(let id):
            Log.shared.add("notification action: \(action.rawValue) too large for a push")
            model.want(record.host)
            guard waits(id), !sendsNow(id, record.host, model) else { return }
            await tell(String(localized: "Too long to send from a notification — open denrei to send it"), id: id)
        case .refused(let why):
            Log.shared.add("notification action: \(action.rawValue) refused: \(why)")
            switch why {
            case .expired:
                await tell(String(localized: "Not sent: the request went back to the Mac"), id: UUIDv7.make())
            case .resolved:
                await tell(String(localized: "Not sent: the request is no longer open"), id: UUIDv7.make())
            case .tooLong:
                await tell(String(localized: "Not sent: too long. Open denrei to write it there."), id: UUIDv7.make(),
                           opening: record)
            default:
                break
            }
        }
    }

    /// Whether the command still waits in the outbox, unsent: an open channel may have sent
    /// it meanwhile (it then waits for its result as sent), or seen its result (the user was
    /// told then, if there was anything to tell).
    private func waits(_ commandID: String) -> Bool {
        if outbox.entries.contains(where: { $0.commandID == commandID && $0.pushed == nil }) { return true }
        Log.shared.add("notification action: sent or settled meanwhile (\(commandID.suffix(6)))")
        return false
    }

    /// Whether the command is in the outbox and a channel to `host` is up: it sends the
    /// outbox now (a refusal is told).
    private func sendsNow(_ commandID: String, _ host: String, _ model: AppModel) -> Bool {
        guard outbox.entries.contains(where: { $0.commandID == commandID }), let connection = model.host(host),
              connection.state == .online
        else { return false }
        connection.flushOutbox()
        return true
    }

    /// A local notification about something done away from the app (a Live Activity's Stop
    /// that couldn't go), opening `target`'s session when tapped.
    func tell(_ text: String, opening target: OpenTarget?) async {
        guard let center else { return }
        let content = UNMutableNotificationContent()
        content.title = "denrei"
        content.body = text
        if let target { content.userInfo = target.userInfo }
        do {
            try await center.add(UNNotificationRequest(identifier: "\(Self.liveID)\(UUIDv7.make())", content: content, trigger: nil))
        } catch {
            Log.shared.add("notifications: cannot tell the user: \(error)")
        }
    }

    /// A local notification about an action; a tap on it opens `opening`'s session.
    private func tell(_ text: String, id: String, opening: AlertRecord? = nil) async {
        await tell(text, id: id, target: opening.map { OpenTarget(host: $0.host, session: $0.session) })
    }

    private func tell(_ text: String, id: String, target: OpenTarget?) async {
        guard let center else { return }
        let content = UNMutableNotificationContent()
        content.title = "denrei"
        content.body = text
        if let target { content.userInfo = target.userInfo }
        do {
            try await center.add(UNNotificationRequest(identifier: "\(Self.outboxID)\(id)", content: content, trigger: nil))
        } catch {
            Log.shared.add("notifications: cannot tell the user: \(error)")
        }
    }

    /// Approval `n` of `session` was resolved: a notification still showing it offers only
    /// Open, and an action on it isn't sent.
    func resolved(host: String, session: String, n: Int64) {
        // At once (a file made, no more): an action right after must find it.
        records.markResolved(host: host, session: session, n: n)
    }

    /// The identifiers of the local notifications this app posts start with these.
    static let liveID = "denrei.live."
    static let outboxID = "denrei.outbox."

    /// Whether this app posted `request` itself: a local notification, with one of its own
    /// identifiers. A remote one may carry any `userInfo`, and its identifier is the
    /// sender's to choose.
    static func postedHere(_ request: UNNotificationRequest) -> Bool {
        !(request.trigger is UNPushNotificationTrigger)
            && [liveID, outboxID].contains { request.identifier.hasPrefix($0) }
    }

    /// The session a tapped notification opens: the verified record's, when the
    /// notification shows it; one this app posted names its own. What a remote
    /// notification's `userInfo` names is never taken.
    func target(of request: UNNotificationRequest) -> OpenTarget? {
        let content = request.content
        if Self.postedHere(request) { return OpenTarget(userInfo: content.userInfo) }
        guard PushPayload(content.userInfo) != nil,
              let record = AlertRecords.key(userInfo: content.userInfo).flatMap(records.get),
              record.isShown(title: content.title, subtitle: content.subtitle, body: content.body)
        else { return nil }
        return OpenTarget(host: record.host, session: record.session, record: record)
    }

    // MARK: The outbox, for the user

    /// The commands for `host` that the Mac hasn't confirmed.
    func waiting(host: String) -> [OutboxEntry] { waitingEntries.filter { $0.host == host } }

    /// The outbox as last read, off the main thread (`refreshOutbox`).
    private(set) var waitingEntries: [OutboxEntry] = []

    /// Reads the outbox again, off the main thread.
    func refreshOutbox() async {
        let outbox = outbox
        waitingEntries = await Task.detached(priority: .utility) { outbox.entries }.value
    }

    func discard(_ entry: OutboxEntry) async {
        let outbox = outbox
        await Task.detached(priority: .userInitiated) { _ = try? outbox.remove(entry.commandID) }.value
        await refreshOutbox()
    }

    /// Sends a stale command again, as of now: a decision with Face ID, when the user wants
    /// it for approvals.
    func sendAgain(_ entry: OutboxEntry, via connection: HostConnection?) async {
        if entry.approval != nil, !(await AppLock.confirmApproval()) { return }
        let outbox = outbox
        await Task.detached(priority: .userInitiated) { _ = try? outbox.renew(entry.commandID, nowMS: Date.now.unixMilliseconds) }.value
        connection?.flushOutbox()
        await refreshOutbox()
    }

    /// The Mac answered a command sent from a notification with a refusal, or with a
    /// message (a stop with nothing to stop): the user is told. The entry is gone by then, so
    /// nothing offers to send it again; a request that changed is never retried.
    func settled(_ entry: OutboxEntry, _ result: CommandResult) async {
        let text: String
        if result.ok {
            guard let message = result.message else { return }
            text = String(localized: "\(entry.userText): \(message.userText)", comment: "What was asked of the Mac, then what it said")
        } else if result.code == "changed" {
            // Not a failure to send: the Mac got it and didn't apply it. Usually the request
            // went back to the Mac at the same time; otherwise it is open in denrei as it is now.
            text = String(localized: "Not applied: \(entry.userText). The request changed: answer it at the Mac, or look at it again in denrei")
        } else {
            let why = HostConnection.CommandFailed(code: result.code, message: result.message).userText
            text = String(localized: "Not done: \(entry.userText). \(why)") + Self.replyText(entry)
        }
        await tell(text, id: entry.commandID, target: OpenTarget(host: entry.host, session: entry.session))
    }

    /// A reply's text, so a refused one needn't be written again.
    private static func replyText(_ entry: OutboxEntry) -> String {
        guard let object = try? JSONSerialization.jsonObject(with: entry.json) as? [String: Any],
              object["op"] as? String == "prompt.send", let text = object["text"] as? String
        else { return "" }
        return "\n" + text
    }
}
