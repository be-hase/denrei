import DenreiKit
import Foundation

// Launching and resuming sessions from this device (docs/spec/05-protocol.md#launching): over a
// channel only, never through the outbox or a sealed push.

/// What New Session sends. The core in Rust makes one, and keeps it.
struct LaunchRequest: Equatable {
    var agent: Agent
    var candidate: LaunchCandidate
    /// Only for a Git candidate.
    var worktree: Bool
    var prompt: String
    /// The images uploaded for the first prompt.
    var attachments: [String]
    /// The model, effort and permission mode to start with; each left out is the agent's default.
    var settings: LaunchSettings
    /// The agent's conversation to go on with (`resume`), in place of a new one.
    var resume: String?
    /// With `resume`: what the Mac does about a terminal there that has it open.
    var takeOver: TakeOver?
    /// With `resume`: goes on in a copy of it.
    var copy = false
    /// With `resume`: opens it as it is at the Mac, to be read.
    var read = false
    /// Its title, to show when the request is put back in the form; the Mac isn't sent it.
    var resumeTitle: String?
    /// With `resume`, for a conversation the Mac has open: it is opened to be read. This was
    /// written in the form, and goes to its session's composer; the Mac isn't sent it.
    var draft: String?

    init(
        agent: Agent, candidate: LaunchCandidate, worktree: Bool = false, prompt: String = "", attachments: [String] = [],
        settings: LaunchSettings = LaunchSettings(), resume: String? = nil, takeOver: TakeOver? = nil,
        copy: Bool = false, read: Bool = false, resumeTitle: String? = nil, draft: String? = nil
    ) {
        self.agent = agent
        self.candidate = candidate
        self.worktree = worktree
        self.prompt = prompt
        self.attachments = attachments
        self.settings = settings
        self.resume = resume
        self.takeOver = takeOver
        self.copy = copy
        self.read = read
        self.resumeTitle = resumeTitle
        self.draft = draft
    }
}

extension LaunchRequest: Decodable, CoreJSON {
    init(from decoder: any Decoder) throws {
        let o = try CoreObject(decoder)
        let path: String = try o("path")
        self.init(
            agent: Agent(rawValue: try o("agent")),
            candidate: LaunchCandidate(
                name: try o.some("name") ?? URL(fileURLWithPath: path).lastPathComponent, path: path, lastUsed: 0, git: try o.on("git")),
            worktree: try o.on("worktree"), prompt: try o.some("prompt") ?? "", attachments: try o.list("attachments"),
            settings: LaunchSettings(model: try o.some("model"), effort: try o.some("effort"), mode: try o.some("mode")),
            resume: try o.some("resume"),
            takeOver: try o.some("hold").map { TakeOver(hold: $0, interrupt: try o.on("interrupt"), whenIdle: try o.on("when_idle")) },
            copy: try o.on("copy"), read: try o.on("read"), resumeTitle: try o.some("title"), draft: try o.some("draft"))
    }

    var inJSON: JSONValue {
        CoreFields([
            "agent": agent.rawValue, "path": candidate.path, "name": candidate.name, "git": candidate.git, "worktree": worktree,
            "prompt": prompt, "attachments": attachments, "model": settings.model, "effort": settings.effort, "mode": settings.mode,
            "resume": resume, "hold": takeOver?.hold, "interrupt": takeOver?.interrupt, "when_idle": takeOver?.whenIdle, "copy": copy,
            "read": read, "title": resumeTitle, "draft": draft,
        ]).inJSON
    }
}

extension TakeOver: CoreJSON {
    var inJSON: JSONValue { .object(["hold": .string(hold), "interrupt": .bool(interrupt), "when_idle": .bool(whenIdle)]) }
}

/// A launch sent whose answer didn't come (a timeout, a dropped channel): sent again with
/// the same command id, it starts nothing twice. Kept per host across restarts of the app.
struct UnansweredLaunch: Equatable, Decodable {
    let request: LaunchRequest
    let commandID: String
    private let at: Int64
    /// When the user asked for it: sent again with it, so a retry too late is refused as stale.
    var sentAt: Date { Date(milliseconds: at) }

    private enum CodingKeys: String, CodingKey { case request, commandID = "command", at }
}

/// How the unanswered launch was settled by a result that came after its wait was given
/// up: for New session to show.
struct SettledLaunch: Equatable, Decodable {
    let commandID: String
    /// The launch, if the Mac took it.
    let launch: String?
    private let refused: Said?
    /// Why the Mac refused it.
    var refusal: String? { refused?.text }

    private enum CodingKeys: String, CodingKey { case commandID = "command", launch, refused = "refusal" }
}

/// A host-wide notice: about a launch with no session.
struct HostNotice: Identifiable, Equatable, Decodable {
    let id: Int64
    let level: NoticeLevel
    private let said: Said
    var text: String { said.text }
    /// The launch it is about.
    let launch: String?

    init(from decoder: any Decoder) throws {
        let o = try CoreObject(decoder)
        id = try o("id")
        level = NoticeLevel(rawValue: try o("level"))
        said = try o("text")
        launch = try o.some("launch")
    }
}

/// What the core says is another than before of the launches.
struct LaunchChanges: Decodable {
    struct Change: Decodable {
        let launch: Launch
        /// It failed, and what was asked for can be changed in New Session.
        let changeable: Bool

        init(from decoder: any Decoder) throws {
            launch = try Launch(from: decoder)
            changeable = try CoreObject(decoder).on("changeable")
        }
    }

    /// Nil for one that is gone.
    fileprivate let launches: [String: Change?]
    fileprivate let set: CoreSet<Launching>?
    /// What is to be kept across restarts of the app, by its name; nil: nothing of it any more.
    fileprivate let kept: [String: JSONValue?]

    init(from decoder: any Decoder) throws {
        let o = try CoreObject(decoder)
        launches = try o.some("launches") ?? [:]
        set = try o.some("set")
        kept = try o.some("kept") ?? [:]
    }
}

/// The launches of one Mac: what the Mac says of them, and what this device sent for them, kept until
/// it is known how each went (docs/spec/07-ios-app.md#new-session). The core in Rust has the rules
/// (`daemon/crates/denrei-app`); this is what it answered, for the screens, and what it has kept.
@MainActor
@Observable
final class Launching {
    /// Those the welcome listed, starting or bound, and every one updated since.
    private(set) var launches: [String: Launch] = [:]
    /// Those that failed, and can be changed in New Session.
    private(set) var changeable: Set<String> = []
    /// Launches whose stop failed (`launch.stop_failed`), until one is told to have worked
    /// (`launch.stopped`): End tries again.
    private(set) var stopFailures: Set<String> = []
    /// Host-wide notices of the last day, until dismissed.
    private(set) var notices: [HostNotice] = []
    /// Launches this device started that failed, until their reason was seen (`LaunchView`), across
    /// restarts of the app.
    private(set) var unseen: Set<String> = []
    /// The launch New Session sent last, while its answer is unknown: a new try reuses its command.
    private(set) var unanswered: UnansweredLaunch?
    /// Its late result, until New Session shows it.
    private(set) var settled: SettledLaunch?
    /// A launch that failed is asked for again: New Session opens with what was asked.
    private(set) var changeRequest = false

    @ObservationIgnored private unowned let host: HostConnection
    /// The images the core has by their ids, for a session that isn't here yet or for New Session.
    @ObservationIgnored private var chips: [String: ImageChip] = [:]
    private var held: Set<String> = []

    init(host: HostConnection) { self.host = host }

    private func does(_ what: CoreCall) { host.did(launches: what) }

    /// Gives the core what was kept, as the app starts.
    func restore() {
        KeptLaunches.bringUp(host: host.id)
        does(CoreCall("kept", with: KeptLaunches.read(host: host.id)))
    }

    #if DEBUG
    /// As if `request` had been sent before the app started, with no answer.
    func keep(unanswered request: LaunchRequest) {
        does(CoreCall("kept", ["launch.unanswered": CoreFields([
            "request": request, "command": UUIDv7.make(), "at": Date.now.unixMilliseconds,
        ])]))
    }
    #endif

    /// What was kept, when the Mac is forgotten.
    func forget() { does(CoreCall("forget")) }

    func dismiss(notice: Int64) { does(CoreCall("dismiss", ["notice": notice])) }

    /// The reason of a failed launch was shown, or dismissed.
    func sawFailure(_ id: String) { does(CoreCall("saw_failure", ["launch": id])) }

    // What this device sends

    /// A launch goes out: which `attempt` of the command it is matters for an answer that comes late.
    func sending(attempt: String, commandID: String) { does(CoreCall("sending", ["attempt": attempt, "command": commandID])) }

    /// A launch the Mac took, until its first update arrives, which may already have. `resent`: asked for before.
    func accepted(_ launch: Launch, resent: Bool = false) {
        does(CoreCall("accepted", [
            "launch": launch.id, "agent": launch.agent.rawValue, "path": launch.path, "worktree": launch.worktree, "resent": resent,
        ]))
    }

    /// A result no one waits for any more: the unanswered launch's.
    func late(_ r: CommandResult) {
        let launch = r.ok ? HostConnection.launchID(r) : nil
        let why = r.ok ? HostConnection.CommandFailed(code: "bad_response", message: nil)
            : HostConnection.CommandFailed(code: r.code, message: r.message)
        does(CoreCall("late", [
            "id": r.id ?? "", "command": r.commandID, "launch": launch, "refusal": LaunchRefusal.text(why, for: .start),
            "attachments_refused": r.code == "bad_attachment",
        ]))
    }

    // What was written for a launch

    /// What is sent, until it is known to have started, or for the user to have back if it doesn't.
    func keep(_ request: LaunchRequest, of id: String? = nil, commandID: String) {
        does(CoreCall("keep", ["request": request, "launch": id, "command": commandID]))
    }

    /// The Mac opened the conversation as launch `id`: what was written goes to its composer, the
    /// text once.
    func giveDraft(_ text: String?, of id: String, images: ImageDraft? = nil) {
        guard let text else { return }
        let given = images?.handOver() ?? []
        lend(given)
        does(CoreCall("give_draft", ["text": text, "launch": id, "images": given.map(\.id.uuidString)]))
    }

    /// New Session's images, which may go to a session's composer.
    func lend(_ images: [ImageChip]) { for chip in images { chips[chip.id.uuidString] = chip } }

    /// Those of `ids`, for a session's composer or New Session.
    func written(_ ids: [String]) -> [ImageChip] { ids.compactMap { chips[$0] } }

    /// Puts what was asked for with launch `id`, which failed, in New Session.
    func change(failed id: String) { does(CoreCall("change", ["launch": id])) }

    func changeSeen() { does(CoreCall("change_seen")) }

    // What the core says

    /// Takes what changed, and keeps what is to be kept.
    func take(_ changes: LaunchChanges) {
        for (id, change) in changes.launches {
            launches[id] = change?.launch
            if change?.changeable == true { changeable.insert(id) } else { changeable.remove(id) }
        }
        changes.set?.apply(to: self)
        for (name, value) in changes.kept { KeptLaunches.keep(value, name, host: host.id) }
    }

    /// What changed was shown: the images the core doesn't have any more go.
    func letGo() {
        if !chips.isEmpty { chips = chips.filter { held.contains($0.key) } }
    }
}

extension Launching: CoreMirror {
    static func setter(_ name: CoreObject.Name, _ fields: CoreObject) throws -> Setter? {
        switch name.stringValue {
        case "stop_failures": try set(\.stopFailures, name, fields)
        case "notices": try set(\.notices, name, fields)
        case "unseen": try set(\.unseen, name, fields)
        case "unanswered": try set(\.unanswered, name, fields)
        case "settled": try set(\.settled, name, fields)
        case "change_request": try set(\.changeRequest, name, fields)
        case "held_images": try set(\.held, name, fields)
        default: nil
        }
    }
}

extension HostConnection {
    var launches: [String: Launch] { launching.launches }
    var stopFailures: Set<String> { launching.stopFailures }
    var hostNotices: [HostNotice] { launching.notices }
    var unseenFailures: Set<String> { launching.unseen }
    var unansweredLaunch: UnansweredLaunch? { launching.unanswered }
    var settledLaunch: SettledLaunch? { launching.settled }
}

// What the Mac is asked

/// End for a session, while it is confirmed: what is sent, as it was when the confirmation came
/// up.
struct EndRequest {
    var session: SessionModel
    var command: Command.Op
}

/// What `launch.defaults` is asked for.
struct DefaultsFor: Hashable {
    var agent: Agent
    var path: String?
}

extension HostConnection {
    /// Asks the Mac for the models of `agent`'s catalog, for the pickers: Codex's own, and the
    /// Mac's list of Claude Code's. What it had stays if the Mac doesn't answer; a Mac without
    /// a catalog answers with none.
    func loadModels(_ agent: Agent) async {
        guard let result = try? await send(.launchModels(agent: agent)), let said = AgentCatalog.said(result.data, agent: agent) else { return }
        if models[agent] != said.models { models[agent] = said.models }
        if permissionModes[agent] != said.modes { permissionModes[agent] = said.modes }
        note(agent, resumes: Self.resumes(data: result.data))
    }

    private func note(_ agent: Agent, resumes: Bool) {
        guard resumes != resumeAgents.contains(agent) else { return }
        if resumes { resumeAgents.insert(agent) } else { resumeAgents.remove(agent) }
    }

    /// Asks the Mac what `agent` runs with in `path` when nothing is chosen; `path` nil: wherever.
    /// What it said before is dropped first, as it may have changed; a Mac that can't say (an older
    /// one) has none.
    func loadDefaults(_ agent: Agent, path: String? = nil) async {
        guard state == .online else { return }
        let key = DefaultsFor(agent: agent, path: path)
        launchDefaults[key] = nil
        do {
            let result = try await send(.launchDefaults(agent: agent, path: path))
            launchDefaults[key] = .some(LaunchSettings.said(result.data))
        } catch {
            if !Task.isCancelled { launchDefaults[key] = .some(nil) }
        }
    }

    /// What `agent` runs with in `path` when nothing is chosen, as the Mac said. Never what it
    /// said of another place: a project may be set up to ask about more.
    func defaults(_ agent: Agent, path: String? = nil) -> LaunchSettings? {
        launchDefaults[DefaultsFor(agent: agent, path: path)] ?? nil
    }

    /// Whether the Mac is still to say what `agent` runs with in `path`, and may.
    func awaitsDefaults(_ agent: Agent, path: String? = nil) -> Bool {
        state == .online && launchDefaults[DefaultsFor(agent: agent, path: path)] == nil
    }

    /// The Mac said what it takes for `agent`, and doesn't resume its conversations (denrei for
    /// Mac 0.1.4 and older).
    func cannotResume(_ agent: Agent) -> Bool {
        models[agent] != nil && !resumeAgents.contains(agent)
    }

    /// Whether to ask the Mac what it takes for `agent`, once connected: it hasn't said, or it
    /// didn't resume its conversations, which it does once denrei for Mac is updated.
    func asksAgain(_ agent: Agent) -> Bool { !resumeAgents.contains(agent) || models[agent] == nil }

    /// Whether the Mac on this connection resumes `agent`'s conversations (`copy`: and goes on in
    /// copies of them), as its `launch.models` says now; `resumeAgents` follows.
    func takesResume(_ agent: Agent, copy: Bool = false) async throws -> Bool {
        let result = try await send(.launchModels(agent: agent))
        let resumes = Self.resumes(data: result.data)
        note(agent, resumes: resumes)
        guard copy else { return resumes }
        guard case .object(let fields)? = result.data else { return false }
        return resumes && fields["copy"] == .bool(true)
    }

    static func command(_ request: LaunchRequest) -> Command.Op {
        .launchStart(agent: request.agent, path: request.candidate.path, worktree: request.worktree,
                     prompt: request.prompt.isEmpty ? nil : request.prompt, attachments: request.attachments,
                     settings: request.settings, resume: request.resume, takeOver: request.takeOver, copy: request.copy,
                     read: request.read)
    }

    /// Whether a `launch.models` result says the Mac lists and resumes the agent's
    /// conversations (`resume`); an older Mac doesn't say.
    nonisolated static func resumes(data: JSONValue?) -> Bool {
        guard case .object(let fields)? = data else { return false }
        return fields["resume"] == .bool(true)
    }

    /// Changes all the settings of the launched `session` (one left out is the agent's
    /// default), but those in `keep`; what the Mac says happens next ("restarting", say).
    @discardableResult
    func change(settings: LaunchSettings, keep: Set<LaunchSettings.Name> = [], of session: String) async throws -> MacText? {
        try await send(.launchSettings(session: session, settings: settings, keep: keep)).message
    }

    /// Whether `request` fits in one channel message.
    static func fits(_ request: LaunchRequest) -> Bool {
        let json = try? JSONEncoder().encode(Command(command(request)))
        return (json?.count ?? .max) <= Channel.maxPlaintext
    }

    /// Starts `request`; the launch id. What happens next arrives as `launch.updated`
    /// events (`launches`). Sent again with the same `commandID` (`resent`, after a timeout
    /// say), it starts nothing more and gets the same id.
    ///
    /// `images`: those written with the request's `draft`, which go with it.
    ///
    /// A resume goes only to a Mac that takes `resume` (one that doesn't would start a new
    /// conversation instead): this connection is asked first (`launch.models`), and it is
    /// sent only if no other connection came up meanwhile. So does a copy, which an older Mac would
    /// take for a resume of the original. Otherwise it fails as
    /// `unsupported`, and nothing is sent.
    func launch(
        _ request: LaunchRequest, commandID: String = UUIDv7.make(), sentAt: Date = .now, resent: Bool = false,
        images: ImageDraft? = nil, handedOff: @escaping @MainActor () -> Void = {}
    ) async throws -> String {
        var allowed: @MainActor () -> Bool = { true }
        if request.resume != nil {
            let welcome = welcomes
            guard try await takesResume(request.agent, copy: request.copy), welcome == welcomes else {
                throw CommandFailed(code: "unsupported", message: nil)
            }
            allowed = { [weak self] in self?.welcomes == welcome }
        }
        // Kept from before it goes: what becomes of its instruction may be told ahead of the answer,
        // or without one.
        launching.keep(request, commandID: commandID)
        let result = try await send(
            Self.command(request), commandID: commandID, sentAt: sentAt, handedOff: handedOff, allowed: allowed)
        guard let id = Self.launchID(result) else {
            throw CommandFailed(code: "bad_response", message: nil)
        }
        launching.keep(request, of: id, commandID: commandID)
        launching.giveDraft(request.draft, of: id, images: images)
        launching.accepted(
            Launch(id: id, agent: request.agent, path: request.candidate.path, worktree: request.worktree, state: .starting),
            resent: resent)
        return id
    }

    static func launchID(_ result: CommandResult) -> String? {
        guard case .object(let data)? = result.data, case .string(let id)? = data["launch"] else { return nil }
        return id
    }

    /// Whether launch `id` starts: waits for its session, or for its failure. Nil: neither came in
    /// two minutes.
    func started(launch id: String) async -> Bool? {
        let end = ContinuousClock.now + .seconds(120)
        while ContinuousClock.now < end {
            switch launches[id]?.state {
            case .bound?: return true
            case .starting?, nil: break
            default: return false
            }
            try? await Task.sleep(for: .milliseconds(200))
        }
        return nil
    }

    /// Asks the Mac for `session`'s slash commands (`commands.list`). `old`: only if there are none, or
    /// they are old.
    func loadCommands(_ session: SessionModel, old: Bool = false) async {
        guard state == .online, session.loadsCommands(old: old) else { return }
        do {
            session.commandsListed(try await send(.commandsList(session: session.id)).data)
        } catch let failed as CommandFailed where failed.code == "unsupported" {
            session.commandsUnsupported()
        } catch {
            session.commandsFailed(error.userText)
        }
    }
}

extension SessionModel {
    /// End for it, as it is now: it names the launch the session runs in, so one that arrives after
    /// another device ended and resumed the conversation ends nothing of the new launch. Taken as the
    /// confirmation shows, not as it is answered. By the session only when its launch isn't known.
    var endCommand: Command.Op { .sessionEnd(may.launch.map { .launch($0) } ?? .session(id)) }

    /// What a device may do with it, but for what its own screen has: at most one of Resume,
    /// End and Disconnect, then Rename.
    enum Action: Equatable { case resume, end, disconnect, rename }

    var actions: [Action] {
        if may.end { return [.end, .rename] }
        if may.disconnect { return [.disconnect, .rename] }
        return may.resume ? [.resume, .rename] : [.rename]
    }

    static func conversationStays(resumable: Bool) -> String {
        resumable
            ? String(localized: "The conversation stays, and you can resume it at any time.")
            : String(localized: "The conversation stays, and you can continue it at the Mac.")
    }

    /// What a resumption of it sends: its agent and directory, with `settings`.
    func resumeRequest(settings: LaunchSettings, takeOver: TakeOver? = nil, copy: Bool = false, read: Bool = false) -> LaunchRequest? {
        guard let conversation = may.conversation else { return nil }
        let cwd = summary.cwd
        return LaunchRequest(
            agent: summary.agent,
            candidate: LaunchCandidate(name: URL(fileURLWithPath: cwd).lastPathComponent, path: cwd, lastUsed: 0, git: false),
            settings: settings, resume: conversation, takeOver: takeOver, copy: copy, read: read)
    }
}

/// What the user is told when the Mac refuses a launch command.
enum LaunchRefusal {
    /// Which launch command was refused: a code reads differently for each.
    enum Kind {
        case candidates
        case start
        case end
        case settings
        /// A launch that resumes a conversation; its refusals read as a start's otherwise.
        case resume

        init?(_ op: DenreiKit.Command.Op) {
            switch op {
            case .launchCandidates: self = .candidates
            case .launchStart: self = .start
            case .launchSettings: self = .settings
            case .sessionEnd: self = .end
            default: return nil
            }
        }
    }

    static func text(_ error: any Error, for kind: Kind) -> String {
        guard let failed = error as? HostConnection.CommandFailed else { return error.userText }
        // The Mac says how many: that says it all.
        if failed.code == "limit", case .object(let detail)? = failed.message?.detail,
           case .integer(let most)? = detail["running"] {
            return String(localized: "Denrei keeps \(Int(most)) sessions at most. End one first.")
        }
        if kind == .resume {
            if failed.code == "unsupported" {
                return String(localized: "Update Denrei for Mac to resume conversations from this device.")
            }
            // The Mac's own words say why (open elsewhere, no such conversation, its
            // directory gone, the history unreadable).
            if failed.message != nil, ["busy", "not_found", "bad_request", "unavailable"].contains(failed.code) {
                return failed.userText
            }
            switch failed.code {
            case "busy": return String(localized: "This conversation is open on the Mac. Close it there to resume it here.")
            case "not_found": return String(localized: "The Mac no longer has this conversation.")
            default: return text(error, for: .start)
            }
        }
        if failed.code == "not_launched", kind == .settings {
            return String(localized: "Only sessions started from the app have settings to change here.")
        }
        let base: String? = switch (failed.code, kind) {
        case ("bad_setting", _): String(localized: "The Mac didn't take these settings.")
        case ("busy", .settings): String(localized: "The settings can't be changed right now.")
        case ("not_found", .start):
            String(localized: "That directory is no longer one this agent was used in. Pick another from the list.")
        case ("not_found", _): String(localized: "The Mac doesn't know that agent.")
        case ("bad_request", .start): String(localized: "Worktree needs a directory in a Git repository.")
        case ("bad_request", .candidates):
            String(localized: "The Mac's list of directories changed meanwhile. It is loaded again from the start.")
        case ("bad_request", .end): String(localized: "The Mac couldn't read which session to end.")
        case ("unsupported", _): String(localized: "This Mac can't take images with a new session yet. Send them once it has started.")
        case ("stale", _): String(localized: "The request took too long to reach the Mac. Try again.")
        case ("limit", _): String(localized: "The list of sessions is full. End one first.")
        case ("not_launched", _): String(localized: "Only sessions started from the app can be ended here. End this one at the Mac.")
        case ("no_session", _): String(localized: "The Mac doesn't know that session or launch any more.")
        case ("not_allowed", _): String(localized: "Launches can only be sent while connected to the Mac.")
        case ("bad_attachment", _):
            String(localized: "The Mac couldn't use the images as uploaded. Try again to upload them anew.")
        case ("too_large", _): String(localized: "The first prompt is too long to send. Shorten it and launch again.")
        default: nil
        }
        guard let base else { return failed.userText }
        // The Mac's own words, when they add something (the limit's count, say).
        return failed.detail.map { base + "\n(" + $0 + ")" } ?? base
    }

    /// What to do about a failed launch, beside its reason: Claude Code refuses to start in a
    /// directory whose workspace trust wasn't accepted, and the reason says how to accept it.
    static func advice(agent: Agent, reason: MacText?) -> String? {
        // Claude Code's own words, which have no code.
        guard agent == .claude, let reason, reason.english.localizedCaseInsensitiveContains("workspace not trusted") else {
            return nil
        }
        return String(localized: "On the Mac, open Claude Code in this folder once and accept the trust prompt. Then launch again from here.")
    }
}
