import Foundation
import RCAKit

/// One row of a session's timeline.
struct TimelineItem: Identifiable {
    enum Kind {
        case user(text: String, origin: Origin)
        case assistant(markdown: String, final: Bool)
        case tool(Tool)
        case notice(text: String, level: NoticeLevel)
    }

    struct Tool {
        var id: String?
        var name: String
        var summary: String
        var input: JSONValue
        var diff: String?
        /// nil while running.
        var ok: Bool?
        var excerpt: String?
    }

    /// The event's sequence number, or a local id for rows made on this device.
    let id: String
    var at: Date
    var kind: Kind
}

/// What the app knows about one session: its summary and timeline.
@MainActor
@Observable
final class SessionModel: Identifiable {
    let id: String
    var summary: SessionSummary
    private(set) var items: [TimelineItem] = []
    /// A launched session whose agent rca couldn't stop (`launch.stop_failed`).
    private(set) var stopFailed = false

    /// Counts the Ends sent: only the latest decides what a failed stop reads.
    private var endsSent = 0
    /// A failed stop no End sent since has been taken for.
    private var stopFailureHeld = false

    /// An End was sent: a new `launch.stop_failed` says if it failed again. Returns which.
    @discardableResult
    func endTaken() -> Int {
        if stopFailed { stopFailureHeld = true }
        stopFailed = false
        endsSent += 1
        return endsSent
    }
    /// End `attempt` was taken: the Mac tried the stop again. One overtaken by a later End
    /// leaves the failure to that End (it may have been told meanwhile).
    func endAnswered(_ attempt: Int) {
        if attempt == endsSent { stopFailureHeld = false }
    }
    /// End `attempt` was refused, or its answer was lost: unless a later End was sent, a
    /// failed stop is as it was.
    func endNotTaken(_ attempt: Int) {
        if stopFailureHeld, attempt == endsSent { stopFailed = true }
    }
    /// The open approval, if any (only the latest can be answered).
    private(set) var approval: Event.ApprovalRequest?
    /// How recent approvals were resolved, by number (a later `approval.resolved` for the
    /// same request, `expired`, replaces the first).
    private(set) var resolutions: [Int64: Decision] = [:]
    /// Between a welcome and its `caught_up`. The welcome says only whether an approval is
    /// open, not which: one kept from before may have been answered and replaced meanwhile,
    /// so until the replay is over it shows but can't be answered.
    private(set) var catchingUp = false
    /// The last event applied: the resume cursor.
    private(set) var lastSeq: Int64 = 0
    /// Unsent text in the composer.
    var draft = ""
    /// The time of the newest event, for sorting.
    private(set) var lastActivity: Date = .distantPast
    /// The Mac no longer lists it: only a live `session.updated` (or a welcome listing it
    /// again) brings its controls back.
    private var gone = false
    /// The latest assistant line, for the session list.
    private(set) var lastLine: String?

    init(summary: SessionSummary) {
        id = summary.id
        self.summary = summary
    }

    /// A welcome listed the session: its summary is the current state. An approval kept
    /// from before is dropped unless one is still open; the replay brings the open one.
    func welcomed(_ summary: SessionSummary) {
        self.summary = summary
        gone = false
        catchingUp = true
        if summary.turn != .awaitingApproval { approval = nil }
    }

    /// The replay after the welcome is over: what shows now is current.
    func caughtUp() {
        catchingUp = false
    }

    /// The open approval can be answered from here.
    var approvalActionable: Bool { approval != nil && !catchingUp }

    /// `request` is still the open approval, and can be answered: the same request (`n` and
    /// digest) as now, and caught up with the Mac since.
    func canAnswer(_ request: Event.ApprovalRequest) -> Bool {
        guard approvalActionable, let approval else { return false }
        return approval.n == request.n && approval.digest == request.digest
    }

    var title: String {
        if let label = summary.label, !label.isEmpty { return label }
        return URL(fileURLWithPath: summary.cwd).lastPathComponent
    }

    func noteGap(_ reason: String) {
        if reason == "reset" {
            // Another history: what was applied belongs to the old one.
            items.removeAll()
            approval = nil
            resolutions.removeAll()
            lastSeq = 0
            lastLine = nil
        }
        let text = reason == "reset"
            ? String(localized: "The Mac's history was reset.")
            : String(localized: "Earlier history is no longer available.")
        append(TimelineItem(id: "gap-\(UUID())", at: .now, kind: .notice(text: text, level: .info)))
    }

    /// The Mac no longer lists the session: nothing about it can be answered from here.
    func markClosed() {
        gone = true
        summary.status = .closed
        summary.rc = false
        summary.turn = .idle
        approval = nil
    }

    func localNotice(_ text: String, level: NoticeLevel = .info) {
        append(TimelineItem(id: "local-\(UUID())", at: .now, kind: .notice(text: text, level: level)))
    }

    /// Applies one event; events at or below the cursor were applied already. History (the
    /// replay before `caught_up`) adds to the timeline; only `live` events change the
    /// session's state, which the welcome gave.
    func apply(_ event: Event, live: Bool) {
        guard event.seq > lastSeq else { return }
        lastSeq = event.seq
        let at = Date(timeIntervalSince1970: TimeInterval(event.at) / 1000)
        lastActivity = max(lastActivity, at)
        let id = String(event.seq)
        switch event.body {
        case .sessionUpdated(let s):
            // Changed after the welcome, or opened again (rc on in the same session).
            if live {
                summary = s
                gone = false
            }
        case let .sessionConnected(by, _, _, _):
            let text = by == .device
                ? String(localized: "Connected from a device") : String(localized: "Connected at the Mac")
            append(TimelineItem(id: id, at: at, kind: .notice(text: text, level: .info)))
        case let .sessionDisconnected(by, reason):
            let who = by == .device ? String(localized: "from a device") : String(localized: "at the Mac")
            append(TimelineItem(id: id, at: at,
                                kind: .notice(text: String(localized: "Disconnected \(who) (\(reason))"), level: .info)))
            approval = nil
        case let .messageUser(origin, _, text):
            append(TimelineItem(id: id, at: at, kind: .user(text: text, origin: origin)))
        case let .messageAssistant(final, markdown):
            append(TimelineItem(id: id, at: at, kind: .assistant(markdown: markdown, final: final)))
            if let line = markdown.split(separator: "\n").last(where: { !$0.trimmingCharacters(in: .whitespaces).isEmpty }) {
                lastLine = String(line)
            }
        case .toolStarted(let t):
            let tool = TimelineItem.Tool(id: t.toolUseID, name: t.name, summary: t.summary, input: t.input,
                                         diff: t.diff, ok: nil, excerpt: nil)
            append(TimelineItem(id: id, at: at, kind: .tool(tool)))
        case let .toolFinished(toolUseID, ok, excerpt, _):
            // The latest running row of that tool use (or the latest running row at all).
            if let index = items.lastIndex(where: {
                guard case .tool(let t) = $0.kind, t.ok == nil else { return false }
                return t.id == toolUseID
            }), case .tool(var t) = items[index].kind {
                t.ok = ok
                t.excerpt = excerpt
                items[index].kind = .tool(t)
            }
        case .approvalRequested(let a):
            // From history, only while the welcome said an approval is open: the latest
            // request not resolved later in the replay is that one.
            if live || summary.turn == .awaitingApproval { approval = a }
        case let .approvalResolved(n, decision, _):
            if approval?.n == n { approval = nil }
            resolutions[n] = decision
            if resolutions.count > 64, let oldest = resolutions.keys.min() { resolutions[oldest] = nil }
            append(TimelineItem(id: id, at: at,
                                kind: .notice(text: Self.describe(decision), level: .info)))
        case let .turnUpdated(state, _, _):
            if live { summary.turn = state }
        case let .promptState(_, state, reason, position):
            if let text = Self.describe(state, reason: reason, position: position) {
                append(TimelineItem(id: id, at: at, kind: .notice(text: text, level: state == .rejected ? .warn : .info)))
            }
        case let .notice(level, code, text):
            append(TimelineItem(id: id, at: at, kind: .notice(text: text, level: level)))
            // What the launch started couldn't be stopped: End tries again.
            if code == "launch.stop_failed" { stopFailed = true }
        case .unknown, .launchUpdated:
            // Host-wide: HostConnection keeps launches.
            break
        }
        if gone {
            summary.status = .closed
            summary.rc = false
            summary.turn = .idle
            approval = nil
        }
    }

    private func append(_ item: TimelineItem) {
        items.append(item)
        // The timeline keeps the latest rows; older ones are on the Mac.
        if items.count > 2000 { items.removeFirst(items.count - 2000) }
    }

    static func describe(_ decision: Decision) -> String {
        switch decision {
        case .allow: String(localized: "Allowed")
        case .allowSession: String(localized: "Allowed for this session")
        case .deny: String(localized: "Denied")
        case .expired: String(localized: "The approval expired")
        case .pc: String(localized: "Answered at the Mac")
        case .handedBack: String(localized: "Handed back to the Mac")
        default: decision.rawValue
        }
    }

    static func describe(_ state: PromptState, reason: String?, position: Int?) -> String? {
        switch state {
        case .queued:
            position.map { String(localized: "Queued (position \($0))") } ?? String(localized: "Queued")
        case .sent:
            String(localized: "Sent to Codex")
        case .delivered:
            nil  // the message itself appears
        case .discarded:
            String(localized: "Discarded") + (reason.map { ": \($0)" } ?? "")
        case .rejected:
            String(localized: "Not sent") + (reason.map { ": \($0)" } ?? "")
        default:
            String(localized: "May not have arrived")
        }
    }
}

extension SessionSummary {
    /// The section of the session list.
    var section: SessionSection {
        if status == .closed { return .closed }
        if !rc { return .disconnected }
        if turn == .awaitingApproval { return .needsYou }
        if turn == .running || turn == .stopping { return .running }
        return .waiting
    }
}

enum SessionSection: Int, CaseIterable, Identifiable {
    case needsYou, running, waiting, disconnected, closed
    var id: Int { rawValue }

    var title: String {
        switch self {
        case .needsYou: String(localized: "Needs you")
        case .running: String(localized: "Running")
        case .waiting: String(localized: "Waiting for you")
        case .disconnected: String(localized: "Disconnected")
        case .closed: String(localized: "Closed")
        }
    }
}

extension SessionModel: Hashable {
    nonisolated static func == (a: SessionModel, b: SessionModel) -> Bool { a === b }
    nonisolated func hash(into hasher: inout Hasher) { hasher.combine(ObjectIdentifier(self)) }
}
