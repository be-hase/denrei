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
    /// Open at the Mac (`at_mac`), so it can't be resumed until it is closed there.
    var atMac = false
    /// With `atMac`: what has it there. Nil from a Mac that doesn't say.
    var mac: AtMac?

    /// Whether it may be picked: nothing has it, the Mac can close the terminal that does, or it
    /// can be read here.
    var available: Bool { !running && !atMac || mac?.hold != nil || mac?.opens == true }

    /// Whether its title has `query`, or there is none.
    func matches(_ query: String) -> Bool {
        let query = query.trimmingCharacters(in: .whitespacesAndNewlines)
        return query.isEmpty || title?.localizedStandardContains(query) == true
    }
}

/// The past conversations of the directory picked in New Session, and which of them goes on.
@MainActor @Observable
final class ConversationChoice {
    /// A past conversation to pick again once its agent and directory are: of a request put
    /// back in the form (its answer didn't come, say, before the app restarted), or of a form
    /// the lock closed.
    struct Kept: Equatable {
        var agent: Agent
        var candidate: LaunchCandidate
        var conversation: PastConversation
    }

    /// The pages loaded so far, newest first.
    private(set) var list = PastConversations(conversations: [], cursor: nil)
    private(set) var loading = false
    private(set) var error: String?
    /// The conversation picked to go on with; nil: a new conversation.
    private(set) var picked: PastConversation?
    private(set) var kept: Kept?
    /// Only the latest request's answer is used, and only it ends the spinner or shows an
    /// error.
    private var requests = HistoryRequests()

    /// The Mac doesn't list past conversations (an older one).
    var unsupported: Bool { requests.unsupported }

    /// The user picked `conversation` (nil: a new one), in place of whatever was kept.
    func pick(_ conversation: PastConversation?) {
        picked = conversation
        kept = nil
    }

    /// Keeps `kept` to pick once its directory is; nil: nothing more is.
    func keep(_ kept: Kept?) { self.kept = kept }

    /// Another directory or agent (`path` nil: none is picked): what was listed and picked
    /// isn't its, and an answer still to come is dropped. What is kept is picked with its own
    /// directory, waits while none is, and is given up for another.
    func move(to path: String?, of agent: Agent) {
        clear()
        if let kept, kept.agent != agent || (path != nil && kept.candidate.path != path) { self.kept = nil }
        picked = path == nil ? nil : kept?.conversation
    }

    /// The directory of what is kept is picked: so is its conversation.
    func pickKept() {
        if let kept, picked?.id != kept.conversation.id { picked = kept.conversation }
    }

    /// Nothing is listed: there is no Mac or directory to ask for it. What was picked stays.
    func clear() {
        _ = requests.begin()
        list = PastConversations(conversations: [], cursor: nil)
        loading = false
        error = nil
    }

    /// The most pages one request asks for: a page may have nothing to show, with more after
    /// it.
    static let pages = 10

    /// The first page, in place of what was listed (`more`: the next one), from `ask`, which
    /// takes the page's cursor. While a page brings nothing new that `shows` (a search
    /// matches, say), the one after it is asked for too, up to `pages` of them. What was
    /// picked stays: the list is asked for again when the Mac is connected again, and the
    /// form mustn't change under the user.
    func load(
        more: Bool = false, shows: (PastConversation) -> Bool = { _ in true },
        ask: (String?) async throws -> PastConversations
    ) async {
        if !more { clear() }
        guard !unsupported, !more || list.cursor != nil else { return }
        let asked = requests.begin()
        loading = true
        error = nil
        defer { if requests.isLatest(asked) { loading = false } }
        for _ in 0..<Self.pages {
            let cursor = list.cursor
            do {
                let page = try await ask(cursor)
                guard requests.isLatest(asked) else { return }
                // A page may repeat one the list has, if the Mac's list changed in between.
                let known = Set(list.conversations.map(\.id))
                let new = page.conversations.filter { !known.contains($0.id) }
                list.conversations += new
                list.cursor = page.cursor
                // As it is now: one kept has no title, and what has it at the Mac may have changed.
                if let picked, let listed = new.first(where: { $0.id == picked.id }) {
                    self.picked = listed
                }
                if page.cursor == nil || page.cursor == cursor || new.contains(where: shows) { return }
            } catch let failed as HostConnection.CommandFailed where failed.code == "unsupported" {
                requests.refused(asked)
                return
            } catch let failed as HostConnection.CommandFailed where failed.code == "bad_request" && cursor != nil {
                // The Mac no longer takes the cursor (denrei for Mac was updated, say): the
                // list from the start.
                guard requests.isLatest(asked) else { return }
                list = PastConversations(conversations: [], cursor: nil)
            } catch {
                guard requests.isLatest(asked) else { return }
                self.error = error.userText
                return
            }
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
        let yesterday = calendar.date(byAdding: .day, value: -1, to: now)
        func day(_ c: PastConversation) -> Day {
            guard let updated = c.updated else { return .earlier }
            // One the Mac's clock puts a little ahead is today's.
            if updated >= calendar.startOfDay(for: now) { return .today }
            return yesterday.map { calendar.isDate(updated, inSameDayAs: $0) } == true ? .yesterday : .earlier
        }
        let shown = conversations.filter { $0.matches(query) }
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
                    atMac: e["at_mac"] == .bool(true), mac: AtMac(e["mac"])))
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
        let page = PastConversations(data: result.data)
        // For the sessions of these conversations that have no title of their own. What the Mac
        // lists for one the user named is that name, which is only the session's `label`.
        for c in page.conversations {
            let id = agent.rawValue + ":" + c.id
            guard let session = sessions[id] else {
                conversationTitles[id] = c.title
                continue
            }
            if session.summary.label?.isEmpty ?? true { session.conversationTitle = c.title }
        }
        return page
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

    /// Whether a device may resume it here: one in Ended, of an agent the Mac resumes, that End
    /// doesn't apply to (a launch of it still running is ended instead). One that may still be
    /// open at the Mac too: the Resume sheet says to close it there first.
    func resumable(in host: HostConnection) -> Bool {
        guard summary.section == .ended else { return false }
        guard conversationID != nil, host.resumeAgents.contains(summary.agent) else { return false }
        return !endable(in: host)
    }

    /// The settings the Resume sheet starts from: those it last ran with, Default for each it left
    /// to the agent. Never another session's: one may allow more than this one did.
    func resumeSettings(in host: HostConnection) -> SettingsDraft {
        let agent = summary.agent
        var draft = SettingsDraft(agent: agent, settings: summary.launchSettings, catalog: host.models[agent] ?? [],
                                  modes: host.permissionModes[agent])
        draft.use(defaultsOf: host, path: summary.cwd)
        (draft.continues, draft.runs) = (true, summary.launchRuns)
        return draft
    }

    /// What a resumption of it sends: its agent and directory, with `settings`.
    func resumeRequest(settings: LaunchSettings, takeOver: TakeOver? = nil, copy: Bool = false, read: Bool = false) -> LaunchRequest? {
        guard let conversation = conversationID else { return nil }
        let cwd = summary.cwd
        return LaunchRequest(
            agent: summary.agent,
            candidate: LaunchCandidate(name: URL(fileURLWithPath: cwd).lastPathComponent, path: cwd, lastUsed: 0, git: false),
            worktree: false, prompt: "", settings: settings, resume: conversation, takeOver: takeOver, copy: copy, read: read)
    }
}

extension HostConnection {
    /// Goes on in a copy of `session`'s conversation, which another Codex has open, with what the
    /// composer has as its first instruction. That stays in the composer until the copy is there
    /// (`SessionModel.copied`), or for good if it can't be made.
    func continueInCopy(_ session: SessionModel) async {
        guard !session.startingCopy, session.elsewhere != nil else { return }
        session.startingCopy = true
        do {
            let draft = session.draft
            let typed = draft.trimmingCharacters(in: .whitespacesAndNewlines)
            // A skill goes as the agent takes it, as in an instruction.
            let agent = session.summary.agent
            let named = SlashPalette.named(typed, in: session.paletteCommands, agent: agent)
            let text = named.flatMap { $0.0.run == .agent ? PromptCommand(name: $0.0.name, args: $0.1).text(for: agent) : nil }
            let uploaded = session.images.isEmpty ? nil : try await session.images.upload(to: self)
            guard var request = session.resumeRequest(settings: session.summary.launchSettings, copy: true) else {
                session.startingCopy = false
                return
            }
            request.prompt = text ?? typed
            request.attachments = uploaded?.ids ?? []
            guard Self.fits(request) else { throw CommandFailed(code: "too_large", message: nil) }
            let commandID = session.copyAttempts.commandID(for: request)
            let id = try await launch(request, commandID: commandID, handedOff: {
                session.copySent(.init(commandID: commandID, draft: draft, images: uploaded))
            })
            session.copySent(.init(commandID: commandID, draft: draft, images: uploaded))
            session.wait(for: id)
            // It may be there already.
            settleCopies()
        } catch {
            // With its answer lost, the Mac may have taken it: a launch that names the command says so.
            guard session.copying == nil else { return }
            session.startingCopy = false
            session.copyAttempts.failed(error)
            if let refused = error as? CommandFailed {
                session.copyRefused()
                if refused.code == "bad_attachment" { session.images.forgetUploads() }
            }
            // An image that can't be sent says why itself.
            if !(error is AttachmentTransfer.Failure) { session.copyError = LaunchRefusal.text(error, for: .resume) }
        }
    }
}

/// What has the conversation of an ended session at the Mac, for the Resume sheet, as the past
/// conversations of its directory say.
@MainActor @Observable
final class ResumeHold {
    /// Something at the Mac has it.
    private(set) var atMac = false
    /// What has it there; nil from a Mac that doesn't say.
    private(set) var mac: AtMac?
    /// Whether the Mac said.
    private(set) var known = false

    /// The most pages one look asks for: a conversation used lately is on the first.
    static let pages = 5
    /// How often it is looked again while something at the Mac has it: it may be done, or start
    /// to work.
    static let every: Duration = .seconds(5)

    /// Looks for conversation `id`, page by page as `ask` gives them. Nothing changes when it
    /// can't be told.
    func look(for id: String, ask: (String?) async throws -> PastConversations) async {
        var cursor: String?
        for _ in 0..<Self.pages {
            guard let page = try? await ask(cursor), !Task.isCancelled else { return }
            if let conversation = page.conversations.first(where: { $0.id == id }) {
                atMac = conversation.atMac
                mac = conversation.mac
                known = true
                return
            }
            guard let next = page.cursor, next != cursor else { return }
            cursor = next
        }
    }

    /// Looks now, and again for as long as `shown` says that something at the Mac has it, until
    /// the task is cancelled.
    func follow(
        _ id: String, every: Duration = ResumeHold.every, while shown: () -> Bool,
        ask: (String?) async throws -> PastConversations
    ) async {
        repeat {
            await look(for: id, ask: ask)
            guard shown() else { return }
            try? await Task.sleep(for: every)
        } while !Task.isCancelled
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
