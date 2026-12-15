import RCAKit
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

    func didReceive(_ notification: UNNotification) {
        let content = notification.request.content
        // Only the record the extension showed: a payload of a verified alert under other
        // text offers nothing.
        let record = AlertRecords.key(userInfo: content.userInfo)
            .flatMap { AlertRecords(directory: SharedPaths.alerts).get($0) }
            .flatMap { $0.isShown(title: content.title, subtitle: content.subtitle, body: content.body) ? $0 : nil }
        // Answered from this device already (from this alert, or one sent again for the
        // same request): Open only.
        let answered = record.flatMap { r in
            r.approval.map { Outbox(url: SharedPaths.outbox).answered(host: r.host, session: r.session, n: $0.n) }
        } ?? false
        let actions = answered ? [AlertAction.open] : AlertAction.offered(
            for: record, approvalsOpenApp: SharedPaths.defaults.bool(forKey: SharedPaths.faceIDForApprovals),
            nowMS: Date.now.unixMilliseconds)
        extensionContext?.notificationActions = actions.map(\.notificationAction)
        show(ApprovalDetail(title: content.title, text: content.body, approval: record?.approval) { [weak self] in
            self?.extensionContext?.performNotificationDefaultAction()
        })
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
                            .foregroundStyle(.orange)
                    }
                    if let diff = approval.diff {
                        DiffText(diff: diff)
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
                        Text("Not all of this request is shown here, so it can't be allowed from the notification. Open rca to see it and answer, or deny it.")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                } else {
                    Text(text).font(.footnote)
                    Text("Open rca to see this request and answer it.")
                        .font(.caption).foregroundStyle(.secondary)
                }
                Button("Open in rca", action: open)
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

    var body: some View {
        // Every line: Allow is next to it. A push holds at most a few thousand.
        LazyVStack(alignment: .leading, spacing: 0) {
            ForEach(Array(diff.components(separatedBy: "\n").enumerated()), id: \.offset) { _, line in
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
