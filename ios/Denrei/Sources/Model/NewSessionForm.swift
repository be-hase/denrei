import DenreiKit
import Foundation

/// New Session (docs/spec/07-ios-app.md#new-session) as it is filled in. It outlives its sheet when
/// the lock closes that, so what was written is there again. The rules are the core's in Rust
/// (`daemon/crates/denrei-app/src/form.rs`): this has what is shown, asks the Mac what the core wants
/// asked, and has the images.
@MainActor
@Observable
final class NewSessionForm: Identifiable {
    @ObservationIgnored let host: HostConnection
    /// The Mac took what was sent, as the launch of this id: the sheet closes.
    @ObservationIgnored var opens: (String) -> Void = { _ in }
    /// Which form it is to the core.
    @ObservationIgnored private var n: Int64 = 0

    private(set) var agent = LastAgent.read()
    private(set) var query = ""
    /// The directories listed.
    private(set) var candidates: [LaunchCandidate] = []
    private(set) var more = false
    private(set) var loading = false
    private var notLoaded: Said?
    var loadError: String? { notLoaded?.text }
    private var loadedAgain: Said?
    /// The Mac's list changed under the cursor, so it was loaded again from the start.
    var reloaded: String? { loadedAgain?.text }
    /// Another list is to be loaded whenever this is another.
    private(set) var generation: Int64 = 0
    private(set) var selected: LaunchCandidate?
    /// The directory picked, while the list doesn't have it.
    private var apart: LaunchCandidate?
    /// The directories to pick from as they show: the one picked stays in sight, also when a search
    /// doesn't find it.
    var directories: [LaunchCandidate] { (apart.map { [$0] } ?? []) + candidates }
    /// Those in the form itself: the latest, and the one picked.
    private(set) var few: [LaunchCandidate] = []
    /// There are others, in the list.
    private(set) var further = false
    /// The Mac listed the agent's directories.
    private(set) var known = false
    private var inWorktree = false
    /// Each directory's own choice: off until chosen for it.
    var worktree: Bool {
        get { inWorktree }
        set { does("worktree", newValue) }
    }
    private var written = ""
    var prompt: String {
        get { written }
        set { if newValue != written { does("write", newValue) } }
    }
    /// The images of the first prompt.
    let images = ImageDraft()
    private var settings = SettingsDraft(agent: LastAgent.read())
    /// The settings for the agent picked.
    var draft: SettingsDraft {
        get { settings }
        set { if newValue != settings { does("settings", newValue) } }
    }
    /// The conversation picked to go on with; nil: a new one.
    private(set) var picked: PastConversation?
    /// Those of the directory picked.
    private(set) var past = PastList()
    /// The choice of conversation shows.
    private(set) var showsHistory = false
    /// Open, for a conversation the Mac has open: it is only read here.
    private(set) var reads = false
    private var able = false
    /// The choices can't change while a launch is under way or unanswered.
    private(set) var locked = false
    /// The unanswered launch is being changed. It stays kept on the host until another request is
    /// sent: one sent unchanged keeps its command id, so the Mac doesn't start it twice.
    private(set) var editing = false
    private(set) var launching = false
    /// The unanswered request is shown, with what can be done about it: not while one is sent for the first time.
    private(set) var tellsUnanswered = false
    private var asked: AtMac?
    /// What the past conversation picked does at the Mac, while what becomes of that is asked.
    var asking: AtMac? {
        get { asked }
        set { if newValue == nil, asked != nil { does("not_taken") } }
    }
    private var failure: Said?
    /// What the alert tells: the refusal of a launch that was given up waiting for, which is kept, then
    /// what went wrong here.
    var error: String? { host.settledLaunch?.refusal ?? failure?.text }
    /// The launch the Mac took.
    private var launched: String?

    fileprivate init(host: HostConnection) { self.host = host }

    /// What its conversations were searched for when the lock closed it, until they are shown again.
    @ObservationIgnored var searchedConversations: String?

    /// It closes with what is written kept for the next opening, as by the lock.
    @ObservationIgnored private var keepsWritten = false

    /// Something is written in it.
    var hasWritten: Bool { !images.isEmpty || !prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    /// Launch can be tapped.
    var ready: Bool { able && images.sendable }

    /// Has the core do `what`, and shows what changed. Its answer.
    private func did<Answer: Decodable>(_ what: String, _ with: some CoreJSON = CoreFields([:])) -> Answer? {
        host.did(form: n, images: images.chips, CoreCall(what, with: with))
    }

    private func does(_ what: String, _ with: some CoreJSON = CoreFields([:])) { let _: Nothing? = did(what, with) }

    fileprivate func open() {
        does("open", CoreFields([
            "agent": agent.rawValue,
            "remembered": CoreFields(["claude": LaunchSettings.remembered(for: .claude), "codex": LaunchSettings.remembered(for: .codex)]),
        ]))
    }

    /// The sheet closed. By the lock, the form stays for the next opening; else it is given up, or done.
    func closed(locked: Bool) {
        defer { keepsWritten = false }
        guard launched == nil, !locked, !keepsWritten else { return }
        let keeps: [String] = did("cancel") ?? []
        host.closed(self)
        // Its own uploads are discarded on the Mac, but not those of the unanswered request, which may
        // still be sent again.
        images.clear(keeping: Set(keeps))
    }

    /// What is written goes to the composer of `session`, which is opened in place of this form.
    func give(to session: SessionModel) {
        let given = images.handOver()
        host.launching.lend(given)
        session.does(CoreCall("given", ["text": prompt, "images": given.map(\.id.uuidString)]))
    }

    /// New Session of another Mac, in place of this: what is written goes along. If the other one can't
    /// take it, having something of its own, each keeps what it has.
    func move(to other: HostConnection) -> NewSessionForm {
        let form = other.newSession()
        guard !locked else { return form }
        if !form.locked, !form.hasWritten, form.agent != agent { form.does("agent", agent.rawValue) }
        guard hasWritten else { return form }
        if form.locked || form.hasWritten {
            keepsWritten = true
        } else {
            form.prompt = prompt
            form.images.take(images.handOverToAnotherMac(), for: other)
        }
        return form
    }

    // MARK: Picking

    func pick(agent: Agent) {
        LastAgent.picked(agent)
        does("agent", agent.rawValue)
    }

    func search(_ text: String) { if text != query { does("search", text) } }
    func pick(_ candidate: LaunchCandidate) { does("directory", candidate.path) }
    /// One picked before the form was opened, with its agent.
    func place(_ recent: RecentDirectory) {
        guard !locked else { return }
        does("place", CoreFields(["agent": recent.agent.rawValue, "directory": recent.inJSON]))
    }
    /// Nil: a new one.
    func pick(conversation: PastConversation?) { does("conversation", conversation?.id) }
    /// Changing the unanswered request in the form.
    func change() { does("change") }
    func sendAsItWas() { does("as_it_was") }

    // MARK: The lists

    func reload() { does("reload") }

    /// Reconnected after a failed load: it is tried again, and uploads cut off go on.
    func connected() {
        does("connected")
        images.resume(to: host)
    }

    /// The first page of the directories (whenever `generation` moves), or the next.
    func load(more: Bool) async {
        guard let wanted: Wanted.List = did("load", CoreFields(["more": more])) else { return }
        defer { does("load_over", CoreFields(["asked": wanted.asked])) }
        do {
            let query = wanted.query.flatMap { $0.isEmpty ? nil : $0 }
            let result = try await host.send(.launchCandidates(agent: Agent(rawValue: wanted.agent), query: query, cursor: wanted.cursor))
            does("listed", CoreFields(["asked": wanted.asked, "data": resultData(result.data)]))
        } catch {
            does("not_listed", CoreFields([
                "asked": wanted.asked, "more": more, "code": Self.code(error), "why": error.words(for: .candidates),
            ]))
        }
    }

    /// The first page of the picked directory's past conversations (whenever the directory changes), or
    /// the next. While a page brings nothing new that `shows` (a search matches, say), the one after it
    /// is asked for too, up to a few of them.
    func loadHistory(more: Bool, shows: (PastConversation) -> Bool = { _ in true }) async {
        guard let wanted: Wanted.History = did("history", CoreFields(["more": more])) else { return }
        let asked = wanted.page.asked
        defer { does("history_over", CoreFields(["asked": asked])) }
        var next: Wanted.Page? = wanted.page
        while let page = next {
            do {
                let result = try await host.send(.launchHistory(agent: Agent(rawValue: wanted.agent), path: wanted.path, cursor: page.cursor))
                let said: Wanted.Listed? = did("history_listed", CoreFields([
                    "asked": asked, "agent": wanted.agent, "data": resultData(result.data),
                ]))
                let new = Set(said?.new ?? [])
                if past.list.contains(where: { new.contains($0.id) && shows($0) }) { return }
                next = said?.next
            } catch {
                next = did("history_not_listed", CoreFields(["asked": asked, "code": Self.code(error), "why": error.words()]))
            }
        }
    }

    /// What the core wants asked.
    private enum Wanted {
        struct List: Decodable {
            let asked: Int64
            let agent: String
            let query: String?
            let cursor: String?
        }

        struct Page: Decodable {
            let asked: Int64
            let cursor: String?
        }

        struct History: Decodable {
            let agent: String
            let path: String
            let page: Page
        }

        struct Listed: Decodable {
            let new: [String]
            let next: Page?
        }

        /// Launch was tapped: a request to send, or the one to send now.
        struct Launch: Decodable {
            let request: LaunchRequest?
            let send: Send?
        }

        struct Send: Decodable {
            let request: LaunchRequest
            let command: String
            let at: Int64
            /// It was sent before.
            let resent: Bool
            /// What of its settings isn't the Mac's default: the next New Session starts from it.
            let own: LaunchSettings
        }
    }

    private static func code(_ error: any Error) -> String { (error as? HostConnection.CommandFailed)?.code ?? "" }

    // MARK: Launching

    /// `takeOver`: chosen for what `asking` says.
    func launch(taking takeOver: TakeOver? = nil) {
        guard let said: Wanted.Launch = did("launch", CoreFields(["take_over": takeOver])) else { return }
        if let send = said.send { return go(send) }
        guard let request = said.request, images.sendable else { return }
        guard HostConnection.fits(request) else {
            let why = HostConnection.CommandFailed(code: "too_large", message: nil).words(for: .start)
            return does("unsendable", CoreFields(["why": why]))
        }
        // One opened to be read has a draft: nothing is sent to the agent.
        guard !images.isEmpty, request.draft == nil else { return send(request) }
        // The images first: their ids are part of the request.
        does("upload")
        Task {
            do {
                var pictured = request
                repeat {
                    pictured.attachments = try await images.upload(to: host).ids
                } while did("uploaded", CoreFields(["ids": pictured.attachments])) == true
                send(pictured)
            } catch {
                // The chip says why.
                does("not_uploaded", CoreFields(["why": error is AttachmentTransfer.Failure ? nil : error.words()]))
            }
        }
    }

    private func send(_ request: LaunchRequest) {
        guard let said: Wanted.Launch = did("send", CoreFields(["request": request])), let send = said.send else { return }
        go(send)
    }

    private func go(_ sent: Wanted.Send) {
        let (request, command) = (sent.request, sent.command)
        let kind = request.resume == nil ? Asked.start : .resume
        LaunchSettings.remember(sent.own, for: request.agent)
        Task {
            var handed = false
            do {
                let id = try await host.launch(
                    request, commandID: command, sentAt: Date(milliseconds: sent.at), resent: sent.resent, images: images,
                    handedOff: { handed = true })
                does("taken", CoreFields(["command": command, "launch": id]))
            } catch let failed as HostConnection.CommandFailed {
                let again: String? = did("refused", CoreFields([
                    "command": command, "code": failed.code ?? "", "why": failed.words(for: kind),
                    "in_app": failed.message?.code == "codex_open_in_app",
                ]))
                // What has the conversation at the Mac isn't as it was shown.
                if let again { await loadHistory(more: false) { $0.id == again } }
                does("over", CoreFields(["gone": failed.code == "not_found"]))
            } catch {
                does("lost", CoreFields(["command": command, "handed": handed, "why": error.words(for: kind)]))
            }
        }
    }

    /// Whether the launch of a late acceptance can be opened: known as a launch or a session.
    var settledOpenable: Bool {
        guard let id = host.settledLaunch?.launch else { return false }
        return host.launches[id] != nil || host.sessions.values.contains { $0.summary.launchID == id }
    }

    /// The answer to a launch whose wait was given up (also while this was closed).
    func showSettled() { does("settled") }

    /// `error` was read: what it says is done with.
    func acknowledge() { does("read") }

    // MARK: What the core says

    struct Changes: Decodable {
        fileprivate let n: Int64
        fileprivate let set: CoreSet<NewSessionForm>?
        fileprivate let images: [Images]?

        /// What becomes of the images.
        fileprivate enum Images: Decodable {
            /// As uploaded for an earlier request.
            case keep([String])
            /// Written for a conversation, and not sent.
            case take([String])
            /// They are uploaded anew.
            case forget([String])
            case forgetAll
            /// Used by the launch: the Mac keeps them, and this device its copies.
            case handOver

            init(from decoder: any Decoder) throws {
                if let name = try? decoder.singleValueContainer().decode(String.self) {
                    self = name == "forget_all" ? .forgetAll : .handOver
                    return
                }
                let o = try CoreObject(decoder)
                self = if o.has("keep") { .keep(try o("keep")) } else if o.has("take") { .take(try o("take")) } else { .forget(try o("forget")) }
            }
        }
    }

    func take(_ changes: Changes) {
        if n == 0 { n = changes.n }
        guard n == changes.n else { return }
        let before = launched
        changes.set?.apply(to: self)
        for done in changes.images ?? [] {
            switch done {
            case .keep(let ids): images.keep(ids, from: host.host.id)
            case .take(let ids): images.take(host.launching.written(ids), for: host)
            case .forget(let ids): images.forgetUploads(ids)
            case .forgetAll: images.forgetUploads()
            case .handOver: _ = images.handOver()
            }
        }
        if let launched, before == nil {
            host.closed(self)
            opens(launched)
        }
    }
}

extension NewSessionForm: CoreMirror {
    static func setter(_ name: CoreObject.Name, _ fields: CoreObject) throws -> Setter? {
        switch name.stringValue {
        case "agent": try { let agent = Agent(rawValue: try fields(name)); return { $0.agent = agent } }()
        case "query": try set(\.query, name, fields)
        case "candidates": try set(\.candidates, name, fields)
        case "more": try set(\.more, name, fields)
        case "loading": try set(\.loading, name, fields)
        case "load_error": try set(\.notLoaded, name, fields)
        case "reloaded": try set(\.loadedAgain, name, fields)
        case "generation": try set(\.generation, name, fields)
        case "selected": try set(\.selected, name, fields)
        case "apart": try set(\.apart, name, fields)
        case "few": try set(\.few, name, fields)
        case "further": try set(\.further, name, fields)
        case "known": try set(\.known, name, fields)
        case "worktree": try set(\.inWorktree, name, fields)
        case "prompt": try set(\.written, name, fields)
        case "draft": try set(\.settings, name, fields)
        case "picked": try set(\.picked, name, fields)
        case "past": try set(\.past, name, fields)
        case "shows_history": try set(\.showsHistory, name, fields)
        case "opens": try set(\.reads, name, fields)
        case "ready": try set(\.able, name, fields)
        case "locked": try set(\.locked, name, fields)
        case "editing": try set(\.editing, name, fields)
        case "launching": try set(\.launching, name, fields)
        case "tells_unanswered": try set(\.tellsUnanswered, name, fields)
        case "asking": try set(\.asked, name, fields)
        case "error": try set(\.failure, name, fields)
        case "launched": try set(\.launched, name, fields)
        default: nil
        }
    }
}

extension HostConnection {
    /// New Session: as the lock closed it, or a new one.
    func newSession() -> NewSessionForm {
        if let form { return form }
        let new = NewSessionForm(host: self)
        form = new
        new.open()
        return new
    }
}

/// A directory an agent was used in last on a Mac (`Question::Recent` in the core).
struct RecentDirectory: Identifiable, Decodable, CoreJSON {
    let agent: Agent
    let directory: LaunchCandidate

    var id: String { directory.path }

    var inJSON: JSONValue {
        CoreFields(["name": directory.name, "path": directory.path, "last_used": directory.lastUsed, "git": directory.git]).inJSON
    }

    /// Those of `host`, of whichever agent. Throws when the Mac says none.
    @MainActor
    static func of(_ host: HostConnection) async throws -> [RecentDirectory] {
        var lists: [CoreFields] = []
        for agent in [Agent.claude, .codex] {
            let result = try await host.send(.launchCandidates(agent: agent))
            lists.append(["agent": agent.rawValue, "data": resultData(result.data)])
        }
        return SessionCore.ask(CoreCall("recent", with: lists)) ?? []
    }
}
