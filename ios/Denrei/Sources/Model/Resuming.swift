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
    /// denrei's session for it, when denrei has one (remote control was on in it).
    var session: String?

    var denrei: Bool { session != nil }
    /// Whether it may be picked to resume.
    var available: Bool { !running && !atMac }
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
                var session: String?
                if case .string(let s)? = e["session"], !s.isEmpty { session = s }
                list.append(PastConversation(
                    id: id, title: title, updated: updated, running: e["running"] == .bool(true),
                    atMac: e["at_mac"] == .bool(true), session: session))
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
