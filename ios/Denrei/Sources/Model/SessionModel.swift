import DenreiKit
import Foundation

/// One row of a session's timeline.
struct TimelineItem: Identifiable {
    enum Kind {
        case user(text: String, origin: Origin, attachments: [Attachment] = [])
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
        /// An image the agent read, or the tool returned.
        var image: Attachment?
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
    /// The latest final reply that came live (not from history): read aloud when that is on.
    private(set) var latestReply: Reply?
    /// The images of the instruction being written.
    let images = ImageDraft()
    /// The running turn's generation, and when it started (Unix seconds).
    private(set) var turnGen: Int64?
    private(set) var turnStarted: Int?
    /// When the open approval was asked, the last one was resolved, and the turn went idle
    /// (Unix seconds): when the session entered the state a Live Activity shows.
    private(set) var approvalAt: Int?
    private(set) var resolvedAt: Int?
    private(set) var idleSince: Int?
    /// The tools running (tool use id, name), the latest last.
    private var running: [(id: String?, name: String)] = []
    /// The tool running that started last.
    var currentTool: String? { running.last?.name }
    /// The instruction sent last, while its answer is unknown: sent again unchanged, it keeps
    /// its command id (and time), so the Mac runs it once.
    private(set) var unansweredPrompt: UnansweredPrompt?

    struct UnansweredPrompt: Equatable {
        var text: String
        var attachments: [String]
        var commandID: String
        var sentAt: Date
    }

    /// The command for this instruction: the unanswered one if it is the same, else a new one
    /// (the earlier one is given up).
    func promptAttempt(text: String, attachments: [String], now: Date = .now) -> UnansweredPrompt {
        if let u = unansweredPrompt, u.text == text, u.attachments == attachments { return u }
        let attempt = UnansweredPrompt(text: text, attachments: attachments, commandID: UUIDv7.make(), sentAt: now)
        unansweredPrompt = attempt
        return attempt
    }

    /// Answered (or never handed to the channel): a new instruction from now on.
    func promptSettled(_ attempt: UnansweredPrompt) {
        if unansweredPrompt == attempt { unansweredPrompt = nil }
    }

    /// Handed to the channel: its text is kept a while, for the composer to have it back if
    /// the Mac drops it (`attachment_gone`), which may be said before or after its result.
    func promptHanded(_ attempt: UnansweredPrompt) {
        guard !handed.contains(where: { $0.id == attempt.commandID }) else { return }
        handed.append((attempt.commandID, attempt.text))
        if handed.count > 32 { handed.removeFirst(handed.count - 32) }
    }

    /// The Mac dropped the instruction (its words went back into the composer).
    func dropped(_ commandID: String) -> Bool { droppedIDs.contains(commandID) }

    private var handed: [(id: String, text: String)] = []
    private var droppedIDs: [String] = []

    /// The ids of the images its timeline shows.
    var imageIDs: [String] {
        items.flatMap { item -> [String] in
            switch item.kind {
            case .user(_, _, let attachments): attachments.map(\.id)
            case .tool(let tool): tool.image.map { [$0.id] } ?? []
            default: []
            }
        }
    }

    struct Reply: Equatable {
        var id: String
        var markdown: String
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
            let why = DisconnectReason.userText(reason)
            let text = by == .device
                ? String(localized: "Disconnected from a device (\(why))") : String(localized: "Disconnected at the Mac (\(why))")
            append(TimelineItem(id: id, at: at, kind: .notice(text: text, level: .info)))
            approval = nil
        case let .messageUser(origin, _, text, attachments):
            append(TimelineItem(id: id, at: at, kind: .user(text: text, origin: origin, attachments: attachments)))
        case let .messageAssistant(final, markdown):
            append(TimelineItem(id: id, at: at, kind: .assistant(markdown: markdown, final: final)))
            if live, final { latestReply = Reply(id: id, markdown: markdown) }
            if let line = markdown.split(separator: "\n").last(where: { !$0.trimmingCharacters(in: .whitespaces).isEmpty }) {
                lastLine = String(line)
            }
        case .toolStarted(let t):
            let tool = TimelineItem.Tool(id: t.toolUseID, name: t.name, summary: t.summary, input: t.input,
                                         diff: t.diff, ok: nil, excerpt: nil)
            append(TimelineItem(id: id, at: at, kind: .tool(tool)))
            if t.toolUseID != nil { running.removeAll { $0.id == t.toolUseID } }
            running.append((t.toolUseID, t.name))
            if running.count > 16 { running.removeFirst() }
        case let .toolFinished(toolUseID, ok, excerpt, image):
            // That tool use, or without an id the latest one.
            if let i = running.lastIndex(where: { toolUseID == nil || $0.id == toolUseID }) { running.remove(at: i) }
            // The latest running row of that tool use (or the latest running row at all).
            if let index = items.lastIndex(where: {
                guard case .tool(let t) = $0.kind, t.ok == nil else { return false }
                return t.id == toolUseID
            }), case .tool(var t) = items[index].kind {
                t.ok = ok
                t.excerpt = excerpt
                t.image = image
                items[index].kind = .tool(t)
            } else if let image {
                // Its start isn't in the timeline: the image still shows.
                append(TimelineItem(id: id, at: at, kind: .tool(TimelineItem.Tool(
                    id: toolUseID, name: String(localized: "Image"), summary: "", input: .null, ok: ok, excerpt: excerpt,
                    image: image))))
            }
        case .approvalRequested(let a):
            // From history, only while the welcome said an approval is open: the latest
            // request not resolved later in the replay is that one.
            if live || summary.turn == .awaitingApproval {
                approval = a
                approvalAt = Int(event.at / 1000)
            }
        case let .approvalResolved(n, decision, _):
            if approval?.n == n { approval = nil }
            resolvedAt = Int(event.at / 1000)
            resolutions[n] = decision
            if resolutions.count > 64, let oldest = resolutions.keys.min() { resolutions[oldest] = nil }
            append(TimelineItem(id: id, at: at,
                                kind: .notice(text: Self.describe(decision), level: .info)))
        case let .turnUpdated(state, generation, _):
            if live { summary.turn = state }
            // The turn a Live Activity's Stop names, and when it started.
            if state == .idle {
                turnGen = nil
                turnStarted = nil
                if idleSince == nil { idleSince = Int(event.at / 1000) }
                running = []
            } else {
                idleSince = nil
                if generation != turnGen {
                    // A new turn: the last one's tools aren't running (its idle may be missed).
                    if turnGen != nil { running = [] }
                    turnGen = generation
                    turnStarted = Int(event.at / 1000)
                }
            }
        case let .promptState(commandID, state, reason, position):
            if state == .rejected, reason == "attachment_gone",
               let i = handed.firstIndex(where: { $0.id == commandID }) {
                // Nothing reached the agent: the words go back into the composer, once (still
                // there when this comes before the result).
                let text = handed.remove(at: i).text
                droppedIDs = Array((droppedIDs + [commandID]).suffix(32))
                if draft.trimmingCharacters(in: .whitespacesAndNewlines) != text {
                    draft = draft.appending(dictation: text)
                }
            }
            if let text = Self.describe(state, reason: reason, position: position) {
                append(TimelineItem(id: id, at: at, kind: .notice(text: text, level: state == .rejected ? .warn : .info)))
            }
        case let .notice(level, code, text, _):
            // A failed stop of its launch is kept by HostConnection (`stopFailures`).
            append(TimelineItem(id: id, at: at, kind: .notice(text: MacText.notice(code: code, text: text), level: level)))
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
            reason.map { String(localized: "Discarded: \(MacText.userText($0))") } ?? String(localized: "Discarded")
        case .rejected where reason == "attachment_gone":
            String(localized: "Not sent: an image was no longer kept on the Mac, so nothing reached the agent.")
        case .rejected:
            reason.map { String(localized: "Not sent: \(MacText.userText($0))") } ?? String(localized: "Not sent")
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
