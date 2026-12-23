import DenreiKit
import Foundation

// Resuming a conversation from this device (docs/spec/07-ios-app.md#resuming): a launch
// (`launch.start`) with `resume`, the id of the agent's conversation, in its directory.

/// A past conversation of an agent in a directory, as `launch.history` lists it.
struct PastConversation: Identifiable, Equatable {
    /// What `resume` is sent as: Claude Code's session id, Codex's thread id.
    var id: String
    /// Its title, or the start of its first prompt; nil when the agent has none.
    var title: String?
    /// When it was last used.
    var updated: Date?
    /// It may be running, in denrei or at the Mac: it can't be resumed until it ends.
    var running: Bool
    /// Claude Code: open at the Mac (`at_mac`), so it can't be resumed until it is closed
    /// there.
    var atMac = false

    /// Whether it may be picked to resume.
    var available: Bool { !running && !atMac }
}

/// The past conversations of the directory picked in New Session, and which of them goes on.
@MainActor @Observable
final class ConversationChoice {
    /// The pages loaded so far, newest first.
    private(set) var list = PastConversations(conversations: [], cursor: nil)
    private(set) var loading = false
    private(set) var error: String?
    /// The conversation picked to go on with; nil: a new conversation.
    var picked: PastConversation?
    /// Only the latest request's answer is used, and only it ends the spinner or shows an
    /// error.
    private var requests = HistoryRequests()

    /// The Mac doesn't list past conversations (an older one).
    var unsupported: Bool { requests.unsupported }

    /// Another directory or agent: what was listed and picked isn't its, and an answer still
    /// to come is dropped.
    func reset() {
        clear()
        picked = nil
    }

    private func clear() {
        _ = requests.begin()
        list = PastConversations(conversations: [], cursor: nil)
        loading = false
        error = nil
    }

    /// The first page, in place of what was listed (`more`: the next one), from `ask`, which
    /// takes the page's cursor. What was picked stays: the list is asked for again when the
    /// Mac is connected again, and the form mustn't change under the user.
    func load(more: Bool = false, ask: (String?) async throws -> PastConversations) async {
        if !more { clear() }
        guard !unsupported, !more || list.cursor != nil else { return }
        let asked = requests.begin()
        loading = true
        error = nil
        defer { if requests.isLatest(asked) { loading = false } }
        do {
            let page = try await ask(more ? list.cursor : nil)
            guard requests.isLatest(asked) else { return }
            // A page may repeat one the list has, if the Mac's list changed in between.
            let known = Set(list.conversations.map(\.id))
            list.conversations += page.conversations.filter { !known.contains($0.id) }
            list.cursor = page.cursor
        } catch let failed as HostConnection.CommandFailed where failed.code == "unsupported" {
            requests.refused(asked)
        } catch {
            guard requests.isLatest(asked) else { return }
            self.error = error.userText
        }
    }

    /// The first page can't be asked for: the Mac isn't connected.
    func notConnected() {
        clear()
        error = String(localized: "Not connected to the Mac.")
    }
}

/// Past conversations as they are listed: by the day they were last used, newest first.
struct ConversationDay: Identifiable, Equatable {
    enum Day: Hashable { case today, yesterday, earlier }

    var id: Day
    var conversations: [PastConversation]

    /// `conversations` whose titles have `query` (all of them, for none), by day.
    static func days(
        _ conversations: [PastConversation], matching query: String = "", now: Date = .now, calendar: Calendar = .current
    ) -> [ConversationDay] {
        let query = query.trimmingCharacters(in: .whitespacesAndNewlines)
        let yesterday = calendar.date(byAdding: .day, value: -1, to: now)
        func day(_ c: PastConversation) -> Day {
            guard let updated = c.updated else { return .earlier }
            // One the Mac's clock puts a little ahead is today's.
            if updated >= calendar.startOfDay(for: now) { return .today }
            return yesterday.map { calendar.isDate(updated, inSameDayAs: $0) } == true ? .yesterday : .earlier
        }
        let shown = conversations.filter { query.isEmpty || $0.title?.localizedStandardContains(query) == true }
        let byDay = Dictionary(grouping: shown, by: day)
        return [Day.today, .yesterday, .earlier].compactMap { day in
            byDay[day].map { ConversationDay(id: day, conversations: $0) }
        }
    }
}

/// The `launch.history` requests of one New Session sheet: only the latest one's answer
/// counts. A request for a directory picked before, or one sent to a Mac connected
/// before (an older one, say), may answer after a newer one.
struct HistoryRequests {
    private(set) var latest = 0
    /// The Mac doesn't list past conversations, as the latest request's answer said.
    private(set) var unsupported = false

    /// A new request: its number, which its answer is checked by.
    mutating func begin() -> Int {
        latest += 1
        return latest
    }

    func isLatest(_ asked: Int) -> Bool { asked == latest }

    /// Request `asked` was answered `unsupported`: taken only from the latest one.
    mutating func refused(_ asked: Int) {
        if isLatest(asked) { unsupported = true }
    }
}

/// A page of `launch.history`: newest first, with the cursor of the next page if any.
struct PastConversations: Equatable {
    var conversations: [PastConversation]
    var cursor: String?

    /// From a result's `data`; an entry that can't be read is skipped.
    init(data: JSONValue?) {
        guard case .object(let fields)? = data else {
            conversations = []
            cursor = nil
            return
        }
        var list: [PastConversation] = []
        if case .array(let entries)? = fields["conversations"] {
            for case .object(let e) in entries {
                guard case .string(let id)? = e["id"], !id.isEmpty else { continue }
                var title: String?
                if case .string(let t)? = e["title"] {
                    let trimmed = t.trimmingCharacters(in: .whitespacesAndNewlines)
                    title = trimmed.isEmpty ? nil : trimmed
                }
                var updated: Date?
                if case .integer(let ms)? = e["updated_at"], ms > 0 { updated = Date(timeIntervalSince1970: Double(ms) / 1000) }
                list.append(PastConversation(
                    id: id, title: title, updated: updated, running: e["running"] == .bool(true),
                    atMac: e["at_mac"] == .bool(true)))
            }
        }
        conversations = list
        if case .string(let c)? = fields["cursor"] { cursor = c } else { cursor = nil }
    }

    init(conversations: [PastConversation], cursor: String?) {
        self.conversations = conversations
        self.cursor = cursor
    }
}

extension HostConnection {
    /// One page of `agent`'s past conversations in `path`, newest first.
    func history(agent: Agent, path: String, cursor: String?) async throws -> PastConversations {
        let result = try await send(.launchHistory(agent: agent, path: path, cursor: cursor))
        return PastConversations(data: result.data)
    }
}

extension SessionModel {
    /// The id of the agent's conversation, which `resume` takes: what follows the agent in
    /// the session's id (`claude:<session id>`, `codex:<thread id>`).
    var conversationID: String? {
        let agent = summary.agent
        guard agent == .claude || agent == .codex, summary.id.hasPrefix(agent.rawValue + ":") else { return nil }
        let id = String(summary.id.dropFirst(agent.rawValue.count + 1))
        return id.isEmpty ? nil : id
    }

    /// Whether a device may resume it here: one closed or disconnected, of an agent the Mac
    /// resumes, that End doesn't apply to (a launch of it still running is ended instead).
    func resumable(in host: HostConnection) -> Bool {
        guard summary.section == .closed || summary.section == .disconnected else { return false }
        guard conversationID != nil, host.resumeAgents.contains(summary.agent) else { return false }
        return !endable(in: host)
    }

    /// What a resumption of it sends: its agent and directory, with `settings`.
    func resumeRequest(settings: LaunchSettings) -> LaunchRequest? {
        guard let conversation = conversationID else { return nil }
        let cwd = summary.cwd
        return LaunchRequest(
            agent: summary.agent,
            candidate: LaunchCandidate(name: URL(fileURLWithPath: cwd).lastPathComponent, path: cwd, lastUsed: 0, git: false),
            worktree: false, prompt: "", settings: settings, resume: conversation)
    }
}

/// The command id Resume sends a request with. Sent again unchanged while it has no answer
/// (after a timeout, say), it keeps its id, so the Mac starts nothing more. Once the Mac
/// refused it, a try again is a new command: for the same id the Mac gives the same answer.
struct ResumeAttempts {
    private var last: (request: LaunchRequest, commandID: String)?

    /// The id to send `request` with.
    mutating func commandID(for request: LaunchRequest) -> String {
        let id = last.flatMap { $0.request.same(as: request) ? $0.commandID : nil } ?? UUIDv7.make()
        last = (request, id)
        return id
    }

    /// The send of the last request ended with `error`: a refusal is that command's answer.
    mutating func failed(_ error: any Error) {
        if error is HostConnection.CommandFailed { last = nil }
    }
}
