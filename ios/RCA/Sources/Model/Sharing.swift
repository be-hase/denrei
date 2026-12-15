import Foundation
import RCAKit
import WidgetKit

// What the app shares with its extensions: the sessions it last saw (for the share
// extension's list and the attention widget), and the instructions with images the share
// extension left for it to send.

extension AppModel {
    /// Writes the sessions for the extensions when they changed, and sends what was shared
    /// to a Mac that is online.
    func shareSessions() {
        let current = SharedSessions(
            hosts: hosts.map { connection in
                SharedSessions.Host(
                    id: connection.id, name: connection.host.name,
                    sessions: connection.sessions.values
                        .filter { $0.summary.status != .closed }
                        .sorted { $0.lastActivity > $1.lastActivity }
                        .prefix(50)
                        .map { model in
                            let s = model.summary
                            return SharedSessions.Session(
                                id: s.id, agent: s.agent.rawValue, label: s.label,
                                dir: s.cwd.split(separator: "/").last.map(String.init) ?? s.cwd, rc: s.rc,
                                needsYou: s.section == .needsYou,
                                active: Int64(model.lastActivity.timeIntervalSince1970 * 1000))
                        })
            },
            updated: Date.now.unixMilliseconds)
        let file = SharedFile<SharedSessions>(url: SharedPaths.sessions)
        if file.read()?.hosts != current.hosts {
            do {
                try file.update(initial: current) { value in
                    value = current
                    return (true, ())
                }
                WidgetCenter.shared.reloadAllTimelines()
            } catch {
                Log.shared.add("cannot share the session list: \(error)")
            }
        }
        for connection in hosts where connection.state == .online { connection.sendShared() }
    }
}

extension HostConnection {
    /// Sends the instructions with images shared to this Mac's sessions: the images are
    /// uploaded, then the instruction goes with the shared entry's id as its command id, so
    /// sending it again runs it once.
    func sendShared() {
        let queue = SharedPaths.shares
        let waiting = queue.entries.filter { $0.host == id }
        guard state == .online, !waiting.isEmpty, !sharing else { return }
        sharing = true
        Task {
            defer { sharing = false }
            for entry in waiting {
                guard state == .online else { return }
                do {
                    var ids: [String] = []
                    for image in entry.images {
                        guard let data = queue.data(of: image) else { continue }
                        let prepared = PreparedImage(data: data, mime: image.mime, width: 0, height: 0)
                        let attachment = try await upload(prepared) { _ in }
                        if !ids.contains(attachment.id) { ids.append(attachment.id) }
                    }
                    let sentAt = sharedSentAt[entry.id] ?? .now
                    sharedSentAt[entry.id] = sentAt
                    try await send(
                        .promptSend(session: entry.session, text: entry.text, attachments: ids),
                        commandID: entry.id, sentAt: sentAt)
                    queue.remove(entry.id)
                    sharedSentAt[entry.id] = nil
                } catch let failed as CommandFailed {
                    // Answered: it won't go as it is. The session says so.
                    queue.remove(entry.id)
                    sharedSentAt[entry.id] = nil
                    sessions[entry.session]?.localNotice(
                        String(localized: "A shared instruction wasn't sent: \(failed.description)"), level: .warn)
                } catch let refused as AttachmentTransfer.Failure {
                    queue.remove(entry.id)
                    sharedSentAt[entry.id] = nil
                    sessions[entry.session]?.localNotice(
                        String(localized: "A shared instruction wasn't sent: \(ImageDraft.describe(refused))"), level: .warn)
                } catch {
                    // The connection: tried again on the next one.
                    Log.shared.add("shared instruction: not sent yet: \(error)")
                    return
                }
            }
        }
    }
}
