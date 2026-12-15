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
                        .enumerated()
                        // The latest, and every one that needs you (the widget counts them).
                        .filter { $0.offset < 50 || $0.element.summary.section == .needsYou }
                        .map(\.element)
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
    /// sending it again runs it once. Its `sent_at` is when it was shared: the Mac refuses it
    /// if the session's remote control was turned on again since, or if it is more than 10
    /// minutes old (one that old isn't even uploaded). One that doesn't go is told.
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
                    // Tried before: the Mac may have it, and answers as it did.
                    if !Self.sharedTried.contains(entry.id), Date.now.unixMilliseconds - entry.created > OutboxEntry.staleAfter {
                        throw SharedTooOld()
                    }
                    Self.sharedTried.insert(entry.id)
                    var ids: [String] = []
                    // All its images, or none of it: an instruction never goes without one.
                    let images = entry.images.compactMap { image in queue.data(of: image).map { (image, $0) } }
                    guard images.count == entry.images.count else { throw SharedImageMissing() }
                    for (image, data) in images {
                        let prepared = PreparedImage(data: data, mime: image.mime, width: 0, height: 0)
                        let attachment = try await upload(prepared) { _ in }
                        if !ids.contains(attachment.id) { ids.append(attachment.id) }
                    }
                    try await send(
                        .promptSend(session: entry.session, text: entry.text, attachments: ids),
                        commandID: entry.id, sentAt: Date(timeIntervalSince1970: TimeInterval(entry.created) / 1000))
                    queue.remove(entry.id)
                    Self.sharedTried.remove(entry.id)
                    // Sent from here: the session shows on the Lock Screen.
                    if let model = sessions[entry.session] { promptSentHere?(model) }
                } catch let failed as CommandFailed {
                    // Answered: it won't go as it is.
                    sharedRefused(entry, failed.description)
                } catch let refused as AttachmentTransfer.Failure {
                    sharedRefused(entry, ImageDraft.describe(refused))
                } catch is ConnectionError {
                    // The connection: tried again on the next one.
                    Log.shared.add("shared instruction: not sent yet")
                    return
                } catch {
                    sharedRefused(entry, String(describing: error))
                }
            }
        }
    }

    /// Shared instructions tried before, across restarts of the app (the latest 50).
    private static var sharedTried: Set<String> {
        get { Set(UserDefaults.standard.stringArray(forKey: "sharesTried") ?? []) }
        set { UserDefaults.standard.set(Array(newValue.sorted().suffix(50)), forKey: "sharesTried") }
    }

    /// A shared instruction that won't go: it leaves the queue, and the session and a
    /// notification say so.
    private func sharedRefused(_ entry: SharedInstruction, _ why: String) {
        SharedPaths.shares.remove(entry.id)
        Self.sharedTried.remove(entry.id)
        let text = String(localized: "A shared instruction wasn't sent: \(why)")
        sessions[entry.session]?.localNotice(text, level: .warn)
        sharedNotSent?(entry.session, text)
    }
}

/// A shared instruction older than a command may be.
struct SharedTooOld: Error, CustomStringConvertible {
    var description: String { String(localized: "it was shared more than 10 minutes ago") }
}

/// A shared instruction's image is gone from the queue.
struct SharedImageMissing: Error, CustomStringConvertible {
    var description: String { String(localized: "one of its images is gone") }
}
