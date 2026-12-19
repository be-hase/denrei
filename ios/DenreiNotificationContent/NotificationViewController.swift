import DenreiKit
import SwiftUI
import UIKit
import UserNotifications
import UserNotificationsUI

/// The expanded approval (docs/spec/08-notifications.md#actions): the full command, the
/// directory it runs in, the diff and the whole input, from the verified record of the
/// notification shown, and only then its actions. Without a verified record, only Open. The
/// view scrolls (it takes touches), so all of it can be read before Allow.
final class NotificationViewController: UIViewController, UNNotificationContentExtension {
    private var hosting: UIHostingController<ApprovalDetail>?
    /// The payload whose record is on screen, with its actions; `nil` while one is read.
    private var rendered: String?
    /// The payload of the latest delivery: a read for an earlier one is dropped.
    private var current: String?

    func didReceive(_ notification: UNNotification) {
        let content = notification.request.content
        let key = AlertRecords.key(userInfo: content.userInfo)
        let (title, subtitle, body) = (content.title, content.subtitle, content.body)
        // Nothing of an earlier delivery stays while this one's record is read (off the main
        // thread): its text, without details, and Open only.
        current = key
        rendered = nil
        extensionContext?.notificationActions = [AlertAction.open.notificationAction]
        show(ApprovalDetail(title: title, text: body, approval: nil) { [weak self] in
            self?.extensionContext?.performNotificationDefaultAction()
        })
        Task { [weak self] in
            let (record, actions) = await Task.detached(priority: .userInitiated) {
                Self.actions(key: key, title: title, subtitle: subtitle, body: body)
            }.value
            guard let self, self.current == key else { return }
            self.rendered = key
            self.extensionContext?.notificationActions = actions.map(\.notificationAction)
            self.show(ApprovalDetail(title: title, text: body, approval: record?.approval) { [weak self] in
                self?.extensionContext?.performNotificationDefaultAction()
            })
        }
    }

    /// The verified record the notification shows, and the actions it allows now.
    nonisolated private static func actions(
        key: String?, title: String, subtitle: String, body: String
    ) -> (AlertRecord?, [AlertAction]) {
        let records = AlertRecords(directory: SharedPaths.alerts)
        // Only the record the extension showed: a payload of a verified alert under other
        // text offers nothing.
        let record = key
            .flatMap { records.get($0) }
            .flatMap { $0.isShown(title: title, subtitle: subtitle, body: body) ? $0 : nil }
        // Answered from this device already (from this alert, or one sent again for the
        // same request), or known to be resolved: Open only.
        let done = record.flatMap { r in
            r.approval.map {
                records.isResolved(host: r.host, session: r.session, n: $0.n)
                    || Outbox(url: SharedPaths.outbox).answered(host: r.host, session: r.session, n: $0.n)
            }
        } ?? false
        let actions = done ? [AlertAction.open] : AlertAction.offered(
            for: record, approvalsOpenApp: SharedPaths.defaults.bool(forKey: SharedPaths.faceIDForApprovals),
            nowMS: Date.now.unixMilliseconds)
        return (record, actions)
    }

    /// An action is passed on to the app only from the notification whose record is shown:
    /// the app acts on the record of the notification the action names.
    func didReceive(
        _ response: UNNotificationResponse,
        completionHandler completion: @escaping (UNNotificationContentExtensionResponseOption) -> Void
    ) {
        let key = AlertRecords.key(userInfo: response.notification.request.content.userInfo)
        let decides = AlertAction(rawValue: response.actionIdentifier)?.decides ?? false
        if decides, key == nil || key != rendered {
            completion(.doNotDismiss)
            return
        }
        completion(.dismissAndForwardAction)
    }

    private func show(_ detail: ApprovalDetail) {
        if let hosting {
            hosting.rootView = detail
        } else {
            let hosting = UIHostingController(rootView: detail)
            addChild(hosting)
            hosting.view.translatesAutoresizingMaskIntoConstraints = false
            self.view.addSubview(hosting.view)
            NSLayoutConstraint.activate([
                hosting.view.leadingAnchor.constraint(equalTo: self.view.leadingAnchor),
                hosting.view.trailingAnchor.constraint(equalTo: self.view.trailingAnchor),
                hosting.view.topAnchor.constraint(equalTo: self.view.topAnchor),
                hosting.view.bottomAnchor.constraint(equalTo: self.view.bottomAnchor),
            ])
            hosting.didMove(toParent: self)
            self.hosting = hosting
        }
        preferredContentSize = CGSize(width: view.bounds.width, height: 420)
    }
}

/// What will run, in full: the command, the diff, or the whole input.
struct ApprovalDetail: View {
    var title: String
    var text: String
    var approval: AlertRecord.Approval?
    /// Opens the app at this request.
    var open: () -> Void

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 8) {
                Text(title).font(.headline)
                if let approval {
                    Text(approval.tool).font(.subheadline.bold())
                    if let command = approval.command {
                        Text(command)
                            .font(.footnote.monospaced())
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    if let cwd = approval.cwd {
                        Label(cwd, systemImage: "folder")
                            .font(.caption.monospaced())
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    if approval.diffPartial == true {
                        Label("Diff incomplete: it doesn't show the whole change", systemImage: "exclamationmark.triangle.fill")
                            .font(.footnote.bold())
                            .foregroundStyle(Color.warningText)
                    }
                    if let diff = approval.diff {
                        DiffText(diff: diff, detail: approval.diffDetail)
                    }
                    // The whole input, always: the command or diff may not be all of it.
                    Text("Input").font(.caption.bold()).foregroundStyle(.secondary)
                    Text(approval.input.prettyJSON)
                        .font(.caption.monospaced())
                        .frame(maxWidth: .infinity, alignment: .leading)
                    if approval.complete {
                        let rules = SessionRules.lines(approval.sessionRules)
                        if !rules.isEmpty {
                            Text("Allow for This Session also applies, until the session ends: \(rules.joined(separator: "; "))")
                                .font(.caption)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    } else {
                        Text("Not all of this request is shown here, so it can't be allowed from the notification. Open denrei to see it and answer, or deny it.")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                } else {
                    Text(text).font(.footnote)
                    Text("Open denrei to see this request and answer it.")
                        .font(.caption).foregroundStyle(.secondary)
                }
                Button("Open in denrei", action: open)
                    .font(.footnote)
                    .padding(.top, 4)
            }
            .padding(12)
        }
    }
}

/// A unified diff, its added and removed lines tinted.
struct DiffText: View {
    var diff: String
    /// What a diff that stands for one not shown says, by code.
    var detail: JSONValue?

    var body: some View {
        // Every line: Allow is next to it. A push holds at most a few thousand.
        LazyVStack(alignment: .leading, spacing: 0) {
            ForEach(Array(MacText.diff(diff, detail: detail).components(separatedBy: "\n").enumerated()), id: \.offset) { _, line in
                Text(line)
                    .font(.caption.monospaced())
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(tint(line))
            }
        }
    }

    private func tint(_ line: String) -> Color {
        if line.hasPrefix("+"), !line.hasPrefix("+++") { return .green.opacity(0.18) }
        if line.hasPrefix("-"), !line.hasPrefix("---") { return .red.opacity(0.18) }
        return .clear
    }
}
