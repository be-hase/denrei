import DenreiKit
import Foundation
import WidgetKit

// What the app shares with its extensions, each in a group of its own: the sessions that
// need you (for the attention widget), and the sessions to share to with how to prepare
// images (for the share extension). And what the share extension left for it to send.

extension AppModel {
    /// Writes the sessions for the extensions when they changed, takes what was shared, and
    /// sends it to a Mac that is online.
    func shareSessions() {
        let file = SharedFile<SharedSessions>(url: SharedPaths.destinations)
        let before = file.read()
        let current = SharedSessions(
            hosts: hosts.map { connection in
                // Not reached on this run yet: what was last shared of it stays.
                if connection.sessions.isEmpty, connection.state != .online,
                   let kept = before?.hosts.first(where: { $0.id == connection.id }) {
                    return kept
                }
                return SharedSessions.Host(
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
                                // Its name as shown, by the user or the agent.
                                id: s.id, agent: s.agent.rawValue,
                                label: model.title == URL(fileURLWithPath: s.cwd).lastPathComponent ? s.label : model.title,
                                dir: s.cwd.split(separator: "/").last.map(String.init) ?? s.cwd, rc: s.rc,
                                needsYou: s.section == .needsYou,
                                active: Int64(model.lastActivity.timeIntervalSince1970 * 1000))
                        })
            },
            updated: Date.now.unixMilliseconds)
        if before?.hosts != current.hosts { Self.write(current, to: file) }
        // The widget gets the sessions that need you, and nothing else.
        let attention = SharedSessions(
            hosts: current.hosts.map { SharedSessions.Host(id: $0.id, name: $0.name, sessions: $0.sessions.filter(\.needsYou)) },
            updated: current.updated)
        let widget = SharedFile<SharedSessions>(url: SharedPaths.attention)
        if widget.read()?.hosts != attention.hosts, Self.write(attention, to: widget) {
            WidgetCenter.shared.reloadAllTimelines()
        }
        let defaults = SharedPaths.shareDefaults
        defaults.set(Settings.shared.imageLongEdge, forKey: "imageLongEdge")
        defaults.set(Settings.shared.imageFormat.rawValue, forKey: "imageFormat")
        takeShares()
        for connection in hosts where connection.state == .online { connection.sendShared() }
    }

    @discardableResult
    private static func write(_ value: SharedSessions, to file: SharedFile<SharedSessions>) -> Bool {
        do {
            try file.update(initial: value) { stored in
                stored = value
                return (true, ())
            }
            return true
        } catch {
            Log.shared.add("cannot share the session list: \(error)")
            return false
        }
    }

    /// Takes what the share extension left: an instruction without images goes into the
    /// device outbox (as it was shared, with its id as its `command_id`), and one for a Mac
    /// no longer paired fails. Image files nothing names any more go.
    func takeShares() {
        SharedPaths.moveOutOfAppGroup()
        let queue = SharedPaths.shares
        for entry in queue.entries where entry.failure == nil {
            guard let connection = host(entry.host) else {
                Log.shared.add("shared instruction: its Mac is no longer paired")
                queue.fail(entry.id, why: String(localized: "Its Mac is no longer paired."))
                continue
            }
            guard entry.images.isEmpty, entry.sent == nil else {
                if entry.sent == nil, !connection.sharing,
                   Date.now.unixMilliseconds - entry.created > OutboxEntry.staleAfter
                {
                    // Too old to go (and not being sent): not sent, without a channel for it.
                    connection.sharedRefused(entry, SharedTooOld().localizedDescription)
                } else {
                    // Its images go over the channel only.
                    want(entry.host)
                }
                continue
            }
            do {
                let command = Command(
                    .promptSend(session: entry.session, text: entry.text), id: entry.id, commandID: entry.id,
                    sentAt: Date(timeIntervalSince1970: TimeInterval(entry.created) / 1000))
                let kept = try OutboxEntry(
                    command: command, host: entry.host, session: entry.session, summary: OutboxEntry.sharedSummary)
                // Already there (taken before, and not removed here then): the same.
                _ = try outbox.add(kept)
                queue.remove(entry.id)
                want(entry.host)
                connection.flushOutbox()
            } catch {
                // The outbox is full or can't be written: it waits here.
                Log.shared.add("shared instruction: not taken yet: \(error)")
            }
        }
        queue.sweep()
        failedShares = queue.entries.filter { $0.failure != nil }
    }

    /// A shared instruction that wasn't sent, discarded by the user.
    func discardShare(_ id: String) {
        SharedPaths.shares.remove(id)
        failedShares.removeAll { $0.id == id }
    }
}

extension HostConnection {
    /// Sends the instructions with images shared to this Mac's sessions: the images are
    /// uploaded, then the instruction goes with the shared entry's id as its command id, so
    /// sending it again runs it once. Its `sent_at` is when it was shared: the Mac refuses it
    /// if the session's remote control was turned on again since, or if it is more than 10
    /// minutes old (one that old isn't even uploaded). The uploads it goes with are stored
    /// with it before it is handed to the channel, so it is only ever sent again as it was.
    /// One that doesn't go stays as a failure until the user discards it.
    func sendShared() {
        let queue = SharedPaths.shares
        let waiting = queue.entries.filter { $0.host == id && $0.failure == nil && (!$0.images.isEmpty || $0.sent != nil) }
        guard state == .online, !waiting.isEmpty, !sharing else { return }
        sharing = true
        Task {
            defer { sharing = false }
            for entry in waiting {
                guard state == .online else { return }
                do {
                    var ids: [String] = []
                    if let sent = entry.sent {
                        // Sent before, perhaps run: the same again, which the Mac answers as it
                        // did (its uploads aren't made again).
                        ids = sent
                    } else {
                        guard Date.now.unixMilliseconds - entry.created <= OutboxEntry.staleAfter else {
                            throw SharedTooOld()
                        }
                        // All its images, or none of it: an instruction never goes without one.
                        let images = entry.images.compactMap { image in queue.data(of: image).map { (image, $0) } }
                        guard images.count == entry.images.count else { throw SharedImageMissing() }
                        for (image, data) in images {
                            let prepared = PreparedImage(data: data, mime: image.mime, width: 0, height: 0)
                            let attachment = try await upload(prepared) { _ in }
                            if !ids.contains(attachment.id) { ids.append(attachment.id) }
                        }
                        guard queue.sending(entry.id, with: ids) else {
                            Log.shared.add("shared instruction: cannot note its uploads; not sent yet")
                            return
                        }
                        // Noted by another attempt first: those go.
                        ids = queue.entries.first { $0.id == entry.id }?.sent ?? ids
                    }
                    try await send(
                        .promptSend(session: entry.session, text: entry.text, attachments: ids),
                        commandID: entry.id, sentAt: Date(timeIntervalSince1970: TimeInterval(entry.created) / 1000))
                    queue.remove(entry.id)
                } catch let failed as CommandFailed {
                    // Answered: it won't go as it is.
                    sharedRefused(entry, failed.userText)
                } catch let refused as AttachmentTransfer.Failure {
                    sharedRefused(entry, ImageDraft.describe(refused))
                } catch ConnectionError.channel(.tooLarge) {
                    // No channel takes it.
                    sharedRefused(entry, String(localized: "Too long to send."))
                } catch is ConnectionError {
                    // The connection: tried again on the next one.
                    Log.shared.add("shared instruction: not sent yet")
                    return
                } catch {
                    sharedRefused(entry, error.userText)
                }
            }
        }
    }

    /// A shared instruction that won't go: it stays as a failure (without its images) until
    /// it is discarded, and the Mac's list of sessions shows it.
    func sharedRefused(_ entry: SharedInstruction, _ why: String) {
        SharedPaths.shares.fail(entry.id, why: why)
        let text = String(localized: "A shared instruction wasn't sent: \(why)")
        sessions[entry.session]?.localNotice(text, level: .warn)
        sharedNotSent?(entry.session, text)
    }
}

/// A shared instruction older than a command may be.
struct SharedTooOld: LocalizedError {
    var errorDescription: String? { String(localized: "It was shared more than 10 minutes ago.") }
}

/// A shared instruction's image is gone from the queue.
struct SharedImageMissing: LocalizedError {
    var errorDescription: String? { String(localized: "One of its images is gone.") }
}
