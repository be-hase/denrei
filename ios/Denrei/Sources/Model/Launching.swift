import DenreiKit
import Foundation

// Launching sessions from this device (docs/spec/05-protocol.md#launching): over a channel
// only, never through the outbox or a sealed push.

/// What New session sends.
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
        agent: Agent, candidate: LaunchCandidate, worktree: Bool, prompt: String, attachments: [String] = [],
        settings: LaunchSettings = LaunchSettings(), resume: String? = nil, takeOver: TakeOver? = nil,
        copy: Bool = false, read: Bool = false, resumeTitle: String? = nil, draft: String? = nil
    ) {
        self.agent = agent
        self.candidate = candidate
        // A conversation goes on in its own directory.
        self.worktree = worktree && candidate.git && resume == nil
        self.prompt = prompt
        self.attachments = attachments
        self.settings = settings
        self.resume = resume
        self.takeOver = resume == nil ? nil : takeOver
        self.copy = resume != nil && copy
        self.read = resume != nil && read
        self.resumeTitle = resumeTitle
        self.draft = draft
    }

    /// The past conversation it goes on with, for the form to pick again.
    var kept: ConversationChoice.Kept? {
        resume.map {
            var past = PastConversation(id: $0, title: resumeTitle, running: false)
            if copy || draft != nil {
                // Still open at the Mac, until it lists the conversation as it is now.
                var mac = AtMac(place: read ? .unknown : .codex, state: .unknown)
                mac.copy = !read
                mac.read = read
                past.mac = mac
                past.atMac = true
            }
            return .init(agent: agent, candidate: candidate, conversation: past)
        }
    }
}

/// How the unanswered launch was settled by a result that came after its wait was given
/// up: for New session to show.
struct SettledLaunch: Equatable, Codable {
    var commandID: String
    /// The launch, if the Mac took it.
    var launch: String?
    /// Why the Mac refused it.
    var refusal: String?
    /// What was refused, to put back in the form.
    var request: LaunchRequest?
    /// Refused for its images (`bad_attachment`): put back, they are uploaded anew.
    var attachmentsRefused: Bool? = nil
}

/// A launch sent whose answer didn't come (a timeout, a dropped channel): sent again with
/// the same command id, it starts nothing twice. Kept per host across restarts of the app.
struct UnansweredLaunch: Equatable, Codable {
    var request: LaunchRequest
    var commandID: String
    /// When the user asked for it: sent again with it, so a retry too late is refused as stale.
    var sentAt: Date

    init(request: LaunchRequest, commandID: String = UUIDv7.make(), sentAt: Date = .now) {
        self.request = request
        self.commandID = commandID
        self.sentAt = sentAt
    }

    static func key(host: String) -> String { "unansweredLaunch." + host }
}

/// What New session keeps for a host in `defaults` under `key`, across restarts of the app.
nonisolated protocol KeptForHost: Codable {}

nonisolated extension KeptForHost {
    static func stored(_ key: String, in defaults: UserDefaults = .standard) -> Self? {
        defaults.data(forKey: key).flatMap { try? JSONDecoder().decode(Self.self, from: $0) }
    }

    static func store(_ value: Self?, _ key: String, in defaults: UserDefaults = .standard) {
        if let data = value.flatMap({ try? JSONEncoder().encode($0) }) {
            defaults.set(data, forKey: key)
        } else {
            defaults.removeObject(forKey: key)
        }
    }
}

extension UnansweredLaunch: @MainActor KeptForHost {}

/// A failed launch of this device's whose reason wasn't seen yet.
nonisolated struct UnseenFailure: Codable, Equatable, Sendable {
    var id: String
    var agent: String
    var path: String
    var worktree: Bool
    var device: String
    var reason: String?
    /// What `reason` says, by code.
    var detail: JSONValue?
    /// When it was seen failed here, to keep the latest (`HostConnection.keptUnseen`).
    var at: Date?
    /// Shown failed only because nothing said otherwise: the Mac's word replaces it.
    var inferred: Bool?

    init(_ launch: Launch, at: Date = .now, inferred: Bool = false) {
        id = launch.id
        agent = launch.agent.rawValue
        path = launch.path
        worktree = launch.worktree
        device = launch.device
        reason = launch.reason?.english
        detail = launch.reason?.detail
        self.at = at
        self.inferred = inferred ? true : nil
    }

    var launch: Launch {
        Launch(id: id, agent: Agent(rawValue: agent), path: path, worktree: worktree, state: .failed, device: device,
               reason: reason.map { MacText($0, detail: detail) })
    }

    static func key(host: String) -> String { "unseenLaunchFailures." + host }
}

nonisolated extension Array: KeptForHost where Element == UnseenFailure {}

extension SettledLaunch: @MainActor KeptForHost {
    static func key(host: String) -> String { "settledLaunch." + host }
}

extension LaunchRequest {
    /// The same launch: what the Mac is sent is equal.
    func same(as other: LaunchRequest) -> Bool {
        agent == other.agent && candidate.path == other.candidate.path && worktree == other.worktree
            && prompt == other.prompt && attachments == other.attachments && settings == other.settings
            && resume == other.resume && takeOver == other.takeOver && copy == other.copy && read == other.read
    }
}

extension LaunchRequest: Codable {
    private enum Keys: String, CodingKey { case agent, path, name, git, worktree, prompt, attachments, model, effort, mode, resume, takeOver, copy, read, resumeTitle, draft }

    init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        let candidate = LaunchCandidate(
            name: try c.decode(String.self, forKey: .name), path: try c.decode(String.self, forKey: .path),
            lastUsed: 0, git: try c.decode(Bool.self, forKey: .git))
        self.init(
            agent: Agent(rawValue: try c.decode(String.self, forKey: .agent)), candidate: candidate,
            worktree: try c.decode(Bool.self, forKey: .worktree), prompt: try c.decode(String.self, forKey: .prompt),
            attachments: try c.decodeIfPresent([String].self, forKey: .attachments) ?? [],
            settings: LaunchSettings(
                model: try c.decodeIfPresent(String.self, forKey: .model),
                effort: try c.decodeIfPresent(String.self, forKey: .effort),
                mode: try c.decodeIfPresent(String.self, forKey: .mode)),
            resume: try c.decodeIfPresent(String.self, forKey: .resume),
            takeOver: try c.decodeIfPresent(TakeOver.self, forKey: .takeOver),
            copy: try c.decodeIfPresent(Bool.self, forKey: .copy) ?? false,
            read: try c.decodeIfPresent(Bool.self, forKey: .read) ?? false,
            resumeTitle: try c.decodeIfPresent(String.self, forKey: .resumeTitle),
            draft: try c.decodeIfPresent(String.self, forKey: .draft))
    }

    func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: Keys.self)
        try c.encode(agent.rawValue, forKey: .agent)
        try c.encode(candidate.path, forKey: .path)
        try c.encode(candidate.name, forKey: .name)
        try c.encode(candidate.git, forKey: .git)
        try c.encode(worktree, forKey: .worktree)
        try c.encode(prompt, forKey: .prompt)
        if !attachments.isEmpty { try c.encode(attachments, forKey: .attachments) }
        try c.encodeIfPresent(settings.model, forKey: .model)
        try c.encodeIfPresent(settings.effort, forKey: .effort)
        try c.encodeIfPresent(settings.mode, forKey: .mode)
        try c.encodeIfPresent(resume, forKey: .resume)
        try c.encodeIfPresent(takeOver, forKey: .takeOver)
        if copy { try c.encode(true, forKey: .copy) }
        if read { try c.encode(true, forKey: .read) }
        try c.encodeIfPresent(resumeTitle, forKey: .resumeTitle)
        try c.encodeIfPresent(draft, forKey: .draft)
    }
}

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
    /// One page of the directories `agent` was used in, newest first.
    func candidates(agent: Agent, query: String?, cursor: String?) async throws -> LaunchCandidates {
        let query = query.flatMap { $0.isEmpty ? nil : $0 }
        let result = try await send(.launchCandidates(agent: agent, query: query, cursor: cursor))
        return LaunchCandidates(data: result.data)
    }

    /// Asks the Mac for the models of `agent`'s catalog, for the pickers: Codex's own, and the
    /// Mac's list of Claude Code's. What it had stays if the Mac doesn't answer; a Mac without
    /// a catalog answers with none.
    func loadModels(_ agent: Agent) async {
        guard let result = try? await send(.launchModels(agent: agent)) else { return }
        let list = AgentModel.list(data: result.data)
        if models[agent] != list { models[agent] = list }
        let modes = LaunchSettings.permissionModes(data: result.data, agent: agent)
        if permissionModes[agent] != modes { permissionModes[agent] = modes }
        let resumes = Self.resumes(data: result.data)
        if resumes != resumeAgents.contains(agent) {
            if resumes { resumeAgents.insert(agent) } else { resumeAgents.remove(agent) }
        }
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
            launchDefaults[key] = .some(LaunchSettings.defaults(data: result.data))
        } catch {
            if !Task.isCancelled { launchDefaults[key] = .some(nil) }
        }
    }

    /// What `agent` runs with in `path` when nothing is chosen, as the Mac said. Never what it
    /// said of another place: a project may be set up to ask about more.
    func defaults(_ agent: Agent, path: String? = nil) -> LaunchSettings? {
        launchDefaults[DefaultsFor(agent: agent, path: path)] ?? nil
    }

    /// Remembers what of `settings`, launched with in `path`, isn't the Mac's default there: the
    /// next New session for `agent` starts from it.
    func remember(_ settings: LaunchSettings, for agent: Agent, path: String) {
        var draft = SettingsDraft(agent: agent, settings: settings, catalog: models[agent] ?? [])
        draft.use(defaultsOf: self, path: path)
        LaunchSettings.remember(draft.own, for: agent)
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
        if resumes != resumeAgents.contains(agent) {
            if resumes { resumeAgents.insert(agent) } else { resumeAgents.remove(agent) }
        }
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
        keep(request, commandID: commandID)
        let result = try await send(
            Self.command(request), commandID: commandID, sentAt: sentAt, handedOff: handedOff, allowed: allowed)
        guard let id = Self.launchID(result) else {
            throw CommandFailed(code: "bad_response", message: nil)
        }
        keep(request, of: id, commandID: commandID)
        giveDraft(request.draft, of: id, images: images)
        acceptedLaunch(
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

    /// Ends a launched session.
    func end(session: String) async throws {
        try await send(endCommand(session: session))
    }

    /// End for a launched session, as it is now: it names the launch the session runs in, so
    /// one that arrives after another device ended and resumed the conversation ends nothing of
    /// the new launch. Taken as the confirmation shows, not as it is answered. By the session
    /// only when its launch isn't known.
    func endCommand(session: String) -> Command.Op {
        let launch = sessions[session]?.summary.launchID
            ?? launches.values.first { $0.session == session && ($0.active || stopFailures.contains($0.id)) }?.id
        return .sessionEnd(launch.map { .launch($0) } ?? .session(session))
    }

    /// End for `session`, to confirm.
    func endRequest(_ session: SessionModel) -> EndRequest {
        EndRequest(session: session, command: endCommand(session: session.id))
    }

    /// Cancels a launch still starting, or ends the session of one that is bound.
    func end(launch: String) async throws {
        try await send(.sessionEnd(.launch(launch)))
    }

    /// The launch that started `session`, if this device knows it.
    func launch(of session: String) -> Launch? {
        // A conversation resumed has one for each time: the one that runs, else the last seen ended.
        launches.values.filter { $0.session == session }.max {
            ($0.active ? 1 : 0, endedOrder[$0.id, default: 0], $0.id) < ($1.active ? 1 : 0, endedOrder[$1.id, default: 0], $1.id)
        }
    }
}

extension SessionModel {
    /// A launched session still running, which a device may end.
    func endable(in host: HostConnection) -> Bool {
        guard summary.surface == .launched, summary.status != .closed else { return false }
        // Its stop failed: End tries again.
        if stopFailed(in: host) { return true }
        // A Mac that runs device sessions itself (one that says where the conversation is, or
        // resumes the agent's) ends the launch with the session, whether or not this device
        // was told. An older one may leave its agent running.
        if !summary.rc, held != nil || host.resumeAgents.contains(summary.agent) { return false }
        // Once its launch has ended, it is on its way out.
        if let launch = summary.launchID.flatMap({ host.launches[$0] }) ?? host.launch(of: id) { return launch.active }
        return true
    }

    /// What a device may do with it, but for what its own screen has: at most one of Resume,
    /// End and Disconnect, then Rename.
    enum Action: Equatable { case resume, end, disconnect, rename }

    func actions(in host: HostConnection) -> [Action] {
        if endable(in: host) { return [.end, .rename] }
        if disconnectable { return [.disconnect, .rename] }
        if resumable(in: host) { return [.resume, .rename] }
        return [.rename]
    }

    /// Attached at the Mac, and used from devices: only denrei for Mac 0.1.4 and older has
    /// such sessions. A device can't end its agent, and disconnects it instead, which leaves
    /// the agent running at the Mac.
    var disconnectable: Bool { summary.surface != .launched && summary.section != .ended }

    /// Whether ending it here stops or loses something: work under way that is its own, what is
    /// scheduled in it, instructions still waiting, and all of it on a Mac that can't resume the
    /// conversation here. Then it asks first, and so it does when the conversation goes on at the
    /// Mac, to say so. Otherwise nothing changes that matters, since the conversation can be opened
    /// again at any time.
    func endAsks(in host: HostConnection) -> Bool {
        if summary.queue > 0 || host.cannotResume(summary.agent) { return true }
        // Ended, and its agent may run on: End stops it.
        if summary.section == .ended || stopFailed(in: host) { return true }
        return staysAtMac(in: host) || ownWork || scheduled
    }

    /// Ending it stops nothing at the Mac: something else there has the conversation, and goes on
    /// with it.
    func staysAtMac(in host: HostConnection) -> Bool {
        if summary.section == .ended || stopFailed(in: host) { return false }
        if openAtMac { return true }
        if ownWork { return false }
        return elsewhere != nil || (summary.turn != .idle && summary.turnAtMac)
            || summary.background.contains { $0.kind != "schedule" && $0.by == "mac" }
    }

    /// A turn, a background task or a subagent of its own runs: what was started at the Mac goes
    /// on there.
    private var ownWork: Bool {
        (summary.turn != .idle && !summary.turnAtMac) || !summary.subagents.isEmpty
            || summary.background.contains { $0.kind != "schedule" && $0.by != "mac" }
    }

    /// Something is scheduled in it (`/loop`), which runs only while it is open.
    private var scheduled: Bool { summary.background.contains { $0.kind == "schedule" } }

    /// Ending it stops what is scheduled in it: not while the Mac has it, where it goes on.
    var endsSchedule: Bool { scheduled && !openAtMac }

    /// What End says before it ends the session, when it asks: that work under way is
    /// interrupted, what else is lost, and that the conversation stays. One open at the Mac
    /// goes on there: the Mac's denrei doesn't run its agent then, so End stops none.
    func endMessage(in host: HostConnection) -> String {
        var lines = [staysAtMac(in: host)
            ? String(localized: "This session ends here, and its conversation stays open at the Mac.")
            : Self.endMessage(working: ownWork, resumable: !host.cannotResume(summary.agent))]
        if scheduled, !openAtMac {
            lines.append(String(localized: "What is scheduled in it won't run while it's ended."))
        }
        if summary.queue > 0 { lines.append(String(localized: "Instructions still waiting are discarded.")) }
        return lines.joined(separator: "\n")
    }

    static func endMessage(working: Bool, resumable: Bool) -> String {
        let stops = working
            ? String(localized: "Its agent stops on the Mac, and the work under way is interrupted.")
            : String(localized: "Its agent stops on the Mac.")
        return stops + "\n" + conversationStays(resumable: resumable)
    }

    static func conversationStays(resumable: Bool) -> String {
        resumable
            ? String(localized: "The conversation stays, and you can resume it at any time.")
            : String(localized: "The conversation stays, and you can continue it at the Mac.")
    }

    /// What Disconnect says before it does, for a session attached at the Mac.
    func disconnectMessage(in host: HostConnection) -> String {
        host.cannotResume(summary.agent)
            ? String(localized: "Its agent keeps running at the Mac. To continue on this device later, close the session at the Mac, update Denrei for Mac, and resume it here.")
            : String(localized: "Its agent keeps running at the Mac. To continue on this device later, close the session at the Mac and resume it here.")
    }

    /// In place of what it does, for a session in Ended: that it has ended, and what may still
    /// run at the Mac.
    func endedText(in host: HostConnection) -> String {
        if endable(in: host) {
            return String(localized: "Its agent may still be running on the Mac. End the session to stop it.")
        }
        if maybeOpenAtMac { return String(localized: "This session has ended here. It may still be open at the Mac.") }
        if host.cannotResume(summary.agent) {
            return String(localized: "This session has ended. Update Denrei for Mac to resume it here.")
        }
        return String(localized: "This session has ended.")
    }

    /// Ended here, and maybe still open at the Mac: a Claude Code conversation the Mac says is
    /// (`launch.held`), until it is closed there; or a session attached at the Mac, then
    /// disconnected, until the Mac says it closed.
    var maybeOpenAtMac: Bool {
        guard summary.section == .ended, summary.status != .closed else { return false }
        return held == .mac || summary.surface != .launched
    }

    /// A launched session still open: it has settings a device may change.
    var hasSettings: Bool { summary.surface == .launched && summary.section != .ended }

    /// Why its settings can't be changed now, if they can't: only while it is idle, but for
    /// Claude Code in the Mac's denrei.
    func settingsBlocked(in host: HostConnection) -> String? {
        if host.state != .online { return String(localized: "Settings can be changed only while connected to the Mac.") }
        if !summary.rc { return String(localized: "This session has ended.") }
        if summary.launchRestarting { return String(localized: "The session is restarting with the new settings.") }
        // Claude Code that the Mac's denrei runs takes them at any time, a turn under way
        // included; a Mac that doesn't say where the conversation is restarts it for them.
        if takesSettingsAnytime { return nil }
        if approval != nil || summary.turn == .awaitingApproval {
            return String(localized: "An approval is waiting. Settings can be changed once it is answered and the turn has ended.")
        }
        if summary.turn != .idle { return String(localized: "A turn is running. Settings can be changed once it has ended.") }
        return nil
    }

    /// Claude Code takes new settings in place, during a turn too: a session the Mac's denrei
    /// runs (one whose summary says where its conversation is).
    var takesSettingsAnytime: Bool { summary.agent == .claude && held != nil }

    /// Where `/clear` and `/new` start the new session: the directory the session was launched
    /// in. One in a worktree an agent made gets a new worktree of the same repository, since
    /// nothing is launched in the old one.
    func fresh(in host: HostConnection) -> (path: String, worktree: Bool) {
        let cwd = summary.cwd
        let launch = summary.launchID.flatMap { host.launches[$0] } ?? host.launch(of: id)
        let made = launch?.worktree == true || cwd.contains("/.claude/worktrees/") || cwd.contains("/.codex/worktrees/")
        guard made else { return (cwd, false) }
        if let launch { return (launch.path, true) }
        return (cwd.range(of: "/.claude/worktrees/").map { String(cwd[..<$0.lowerBound]) } ?? cwd, true)
    }

    /// What its launch started couldn't be stopped, and no stop since was told.
    func stopFailed(in host: HostConnection) -> Bool {
        guard let launch = summary.launchID ?? host.launch(of: id)?.id else { return false }
        return host.stopFailures.contains(launch)
    }
}

/// A host-wide notice: about a launch with no session.
struct HostNotice: Identifiable, Equatable {
    var id: Int64
    var level: NoticeLevel
    var text: String
    /// The launch it is about.
    var launch: String?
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

/// What the New session form holds beyond its directory list: kept when the lock closes it,
/// and given back when it opens again.
@MainActor
struct LaunchForm {
    var prompt = ""
    var images = ImageDraft()
    /// Changing the unanswered launch.
    var editing = false
    var agent: Agent = .claude
    /// Worktree as chosen for each agent and directory.
    var worktrees: [String: Bool] = [:]
    /// The settings as set for each agent.
    var settings: [String: SettingsDraft] = [:]
    /// The past conversation picked, with its directory.
    var conversation: ConversationChoice.Kept?

    /// What is kept as the form closes: all of it when the lock closed it (even emptied: an
    /// emptied change of a request is still a change), nothing after Cancel or a launch.
    func kept(locked: Bool, taken: Bool) -> LaunchForm? {
        locked && !taken ? self : nil
    }

    /// `self`, kept, given back over the form as it opens: what is written in the form
    /// stays; nothing is put back from the unanswered request.
    func given(over form: LaunchForm) -> LaunchForm {
        var out = form
        if out.prompt.isEmpty { out.prompt = prompt }
        if out.images.isEmpty { out.images = images }
        out.agent = agent
        out.worktrees.merge(worktrees) { _, saved in saved }
        out.settings.merge(settings) { _, saved in saved }
        out.conversation = conversation
        if editing { out.editing = true }
        return out
    }
}

/// The settings of a launch (docs/spec/07-ios-app.md#new-session) or of a launched
/// session (#session) as the form has them.
struct SettingsDraft: Equatable {
    /// The model picked: the agent's default, one offered, or one typed in.
    enum Model: Hashable {
        case standard
        case named(String)
        case other
    }

    var agent: Agent
    /// The model as set; the picker sets it with `pick(_:)`, which fits the effort to it.
    var model: Model
    /// The model typed in, for `.other`.
    var otherModel: String {
        didSet { if otherModel != oldValue { edited = true } }
    }
    /// The model was picked or typed in here, not taken from the settings the form began with.
    private var edited = false
    /// nil: the agent's default.
    var effort: String?
    /// The permission mode (Claude Code's, or Codex's approval mode); nil: the agent's default.
    var mode: String?
    /// The modes the Mac listed for the agent; nil: not asked yet (`PermissionModes.offered`).
    var listedModes: [String]?
    /// What a running session has now; nil for a launch.
    var current: LaunchSettings?
    /// ...and what it runs with, chosen or not.
    var runs = LaunchSettings()
    /// What the agent runs with when nothing is chosen; nil when the Mac hasn't said, or can't.
    var defaults: LaunchSettings?
    /// The Mac is still to say.
    var awaitsDefaults = false
    /// A past conversation goes on: with none chosen, in the model it last ran with (`runs`, as far
    /// as it is known), and for Codex with its effort.
    var continues = false
    /// The models of the agent's catalog, as the Mac gave them (`use(_:)`).
    private(set) var catalog: [AgentModel]

    init(agent: Agent, settings: LaunchSettings = LaunchSettings(), current: LaunchSettings? = nil,
         catalog: [AgentModel] = [], modes: [String]? = nil) {
        self.agent = agent
        listedModes = modes
        self.current = current
        self.catalog = catalog
        (model, otherModel) = Self.picked(settings.model, in: catalog)
        effort = settings.effort
        mode = settings.mode
    }

    /// How `model` is picked: by its name when the catalog has it, otherwise typed in.
    private static func picked(_ model: String?, in catalog: [AgentModel]) -> (Model, String) {
        guard let model else { return (.standard, "") }
        return catalog.contains { $0.model == model } ? (.named(model), "") : (.other, model)
    }

    /// Takes the catalog the Mac gave: a model the form began with (remembered, or the
    /// session's) that is one of its models is then picked by its name. One being typed in
    /// is left as it is, so the field stays while it is typed. The effort stays as it is
    /// (offered also when the model doesn't list it).
    mutating func use(_ catalog: [AgentModel]) {
        guard catalog != self.catalog else { return }
        self.catalog = catalog
        if !edited, model == .other, catalog.contains(where: { $0.model == typedModel }) {
            // The same model either way: the effort isn't changed.
            model = .named(typedModel)
            otherModel = ""
        }
    }

    /// The model picked in the picker. An effort the model doesn't take goes back to Default,
    /// or where Default isn't offered, to the model's default or its first level. Other…
    /// keeps the effort: the model isn't typed in yet.
    mutating func pick(_ model: Model) {
        guard model != shownModel else { return }
        self.model = model
        edited = true
        guard let effort, model != .other else { return }
        let offered = offeredEfforts(model: model, typed: otherModel)
        guard !offered.contains(effort) else { return }
        let fallback = agent == .codex && model == .standard ? catalog.first?.defaultEffort : defaultEffort
        self.effort = effortDefaultOffered ? nil : (fallback ?? offered.first ?? effort)
    }

    /// The model that runs with none chosen: the running session's, or the Mac's default, by its id
    /// in the catalog; nil when the Mac doesn't say.
    var standardModel: String? {
        let runs = continues || current != nil && current?.model == nil ? self.runs.model : nil
        guard let model = runs ?? (continues ? nil : defaults?.model) else { return nil }
        return AgentModel.entry(ofReplying: model, in: catalog)?.model ?? model
    }

    /// The effort that runs with none chosen, with the model picked; nil when it isn't known.
    var standardEffort: String? {
        if let current, current.effort == nil, let effort = runs.effort, resolved(model) == resolved(current.model) {
            return effort
        }
        if continues {
            guard model == .standard || resolved(model) == standardModel else { return nil }
            return agent == .codex ? runs.effort : defaults?.effort
        }
        // The Mac's is of its default model, left to it: Codex keeps the effort it has with another.
        guard modelDefaultOffered, let model = resolved(model), model == standardModel, let own = defaults?.model,
              model == (AgentModel.entry(ofReplying: own, in: catalog)?.model ?? own)
        else { return nil }
        return defaults?.effort
    }

    /// The effort sent for a model other than the one that runs with none chosen, or than the
    /// session's, while none is chosen: the level that runs otherwise, if the model takes it, else
    /// the model's own. nil when the Mac doesn't say.
    private var effortForModel: String? {
        let runs = continues || current != nil && current?.effort == nil ? self.runs.effort : nil
        // Unchanged, the session's stays what it is, known or not.
        guard current == nil || resolved(model) != resolved(current?.model), !(continues && model == .standard), let level = runs ?? defaults?.effort else { return nil }
        let offered = offeredEfforts(model: model, typed: otherModel)
        return offered.contains(level) ? level : defaultEffort ?? offered.first
    }

    /// The permission mode that runs with none chosen; nil when it isn't known, or is none denrei
    /// has a name for.
    var standardMode: String? { (current != nil && current?.mode == nil ? runs.mode : nil) ?? defaults?.mode }

    /// The id of the model that is `picked`: one chosen, or the one that runs with none.
    private func resolved(_ picked: Model) -> String? {
        switch picked {
        case .standard: standardModel
        case .named(let name): name
        case .other: typedModel
        }
    }

    private func resolved(_ model: String?) -> String? { model ?? standardModel }

    /// What the pickers show: what is chosen, else what runs then; Default only when that isn't
    /// known.
    var shownModel: Model { model == .standard ? standardModel.map(Model.named) ?? .standard : model }
    var shownEffort: String? { effort ?? standardEffort ?? effortForModel }
    var shownMode: String? { mode ?? standardMode }

    /// Whether the pickers have a Default: only where the Mac doesn't say what that is.
    var modelDefaultListed: Bool { modelDefaultOffered && standardModel == nil }
    var effortDefaultListed: Bool { effortDefaultOffered && (shownEffort == nil || defaults?.effort == nil && standardEffort == nil) }
    var modeDefaultListed: Bool { modeDefaultOffered && standardMode == nil }

    /// Default for the model is offered: Codex can't take a running session back to its own
    /// default once one is set.
    var modelDefaultOffered: Bool { agent != .codex || current?.model == nil }
    var effortDefaultOffered: Bool { agent != .codex || current?.effort == nil }

    /// The models offered by name: the catalog's, and one picked that isn't among them.
    var models: [String] {
        let offered = catalog.map(\.model)
        guard case .named(let name) = shownModel, !offered.contains(name) else { return offered }
        return offered + [name]
    }

    /// ...those the agent recommends, or the earlier ones it lists apart.
    func models(older: Bool) -> [String] {
        let apart = Set(catalog.filter(\.isOlder).map(\.model))
        return models.filter { apart.contains($0) == older }
    }

    /// The catalog's entry for `model` (picked, or typed in), if it has one.
    private func entry(model: Model, typed: String) -> AgentModel? {
        switch model {
        case .standard: standardModel.flatMap { name in catalog.first { $0.model == name } }
        case .named(let name): catalog.first { $0.model == name }
        case .other:
            catalog.first { $0.model == typed.trimmingCharacters(in: .whitespacesAndNewlines) }
        }
    }

    /// The effort levels offered for `model`: those the catalog has for it. For Default, for
    /// Codex those of the catalog's first model, which it runs unless its configuration on the
    /// Mac names another, and for Claude Code its fixed list. Without a catalog entry, the
    /// agent's fixed list.
    private func offeredEfforts(model: Model, typed: String) -> [String] {
        if case .standard = model, standardModel == nil {
            if agent == .codex, let first = catalog.first { return first.efforts }
            return LaunchSettings.efforts(agent)
        }
        return entry(model: model, typed: typed)?.efforts ?? LaunchSettings.efforts(agent)
    }

    /// The effort levels offered, with one set that isn't among them (set at the Mac, say).
    var efforts: [String] {
        let offered = offeredEfforts(model: model, typed: otherModel)
        guard let shownEffort, !offered.contains(shownEffort) else { return offered }
        return offered + [shownEffort]
    }

    /// The effort the model picked runs with when none is chosen, as its catalog entry says.
    /// None for Default: the agent's configuration on the Mac may choose the model and effort.
    var defaultEffort: String? { entry(model: model, typed: otherModel)?.defaultEffort }

    /// An effort level as the picker shows it: the model's default marked where Default isn't
    /// offered (Default, which leaves the effort to the agent's configuration on the Mac, is
    /// the one way the picker says "default" otherwise).
    func effortLabel(_ effort: String) -> String {
        let name = Self.effortName(effort)
        guard effort == defaultEffort, !effortDefaultOffered else { return name }
        return String(localized: "\(name) (model default)", comment: "An effort level, the one the model runs with when none is chosen")
    }

    /// A model's name as shown: the catalog's name for one of its models.
    func modelName(_ model: String) -> String {
        catalog.first { $0.model == model }?.name
            ?? (model == standardModel ? AgentModel.name(ofReplying: model, in: catalog) : Self.modelName(model))
    }

    /// The permission modes offered, with one set that isn't among them.
    var modes: [String] {
        let offered = PermissionModes.offered(agent, listed: listedModes)
        // Without modes to offer (an older Mac's Codex), none is picked.
        guard let shown = offered.isEmpty ? mode : shownMode, !offered.contains(shown) else { return offered }
        return offered + [shown]
    }

    /// Whether Default is offered for the mode (`PermissionModes.defaultOffered`).
    var modeDefaultOffered: Bool {
        PermissionModes.defaultOffered(agent, current: current?.mode, running: current != nil)
    }

    /// The model typed in, as sent.
    private var typedModel: String { otherModel.trimmingCharacters(in: .whitespacesAndNewlines) }

    /// What is wrong with the model typed in, when something is.
    var modelProblem: String? {
        guard model == .other, !typedModel.isEmpty, !LaunchSettings.validModel(typedModel) else { return nil }
        return String(localized: "A model name is up to 64 letters, digits and . - _ : [ ], and doesn't start with -.")
    }

    /// What is sent; nil while the model typed in isn't one (or none is typed yet), or while
    /// a default Codex can't take is picked.
    var settings: LaunchSettings? {
        let name: String?
        switch model {
        case .standard: name = nil
        case .named(let n): name = n
        case .other:
            guard LaunchSettings.validModel(typedModel) else { return nil }
            name = typedModel
        }
        if name == nil, !modelDefaultOffered { return nil }
        var effort = effort
        if effort == nil, standardEffort == nil { effort = effortForModel }
        if effort == nil, !effortDefaultOffered { return nil }
        // A launch names the mode shown, so that it never runs in another.
        var settings = LaunchSettings(model: name, effort: effort, mode: current == nil && !modes.isEmpty ? shownMode : mode)
        // A model or an effort that is the default anyway stays the Mac's, unless it is what the
        // session has.
        if modelDefaultOffered, name == standardModel, name != current?.model { settings.model = nil }
        if effortDefaultOffered, settings.model == nil, effort == standardEffort, effort != current?.effort { settings.effort = nil }
        return settings
    }

    /// What of `settings` isn't the Mac's default.
    var own: LaunchSettings {
        var own = settings ?? LaunchSettings()
        if own.mode == standardMode { own.mode = nil }
        return own
    }

    /// The running session's settings changed from `before` to `now` meanwhile, from another device,
    /// say: an untouched draft shows the new ones. An edited one keeps what was changed in it, and
    /// takes the rest, as the Mac will (`kept`).
    mutating func follow(_ now: LaunchSettings, from before: LaunchSettings) {
        if settings == before {
            (model, otherModel) = Self.picked(now.model, in: catalog)
            (effort, mode, current) = (now.effort, now.mode, now)
            edited = false
        } else {
            let kept = kept
            current = now
            mode = now.mode
            if kept.contains(.model) { (model, otherModel) = Self.picked(now.model, in: catalog) }
            if kept.contains(.effort) { effort = now.effort }
        }
    }

    /// What isn't changed here, and is the session's to keep: another device may change it as this
    /// is sent. The mode always: Model and Effort doesn't show it.
    var kept: Set<LaunchSettings.Name> {
        var kept: Set<LaunchSettings.Name> = [.mode]
        guard let settings, let current else { return kept }
        if settings.model == current.model { kept.insert(.model) }
        // The level goes with the model it was picked for.
        if settings.effort == current.effort, settings.model == current.model { kept.insert(.effort) }
        return kept
    }

    /// Different from what the session has now (always for a launch).
    var changed: Bool {
        guard let settings else { return false }
        return current == nil || settings != current
    }

    /// One line for the settings, as the pickers show them: "Default" when they are the agent's and
    /// the Mac doesn't say what those are.
    var summary: String {
        guard settings != nil || current == nil else { return Self.summary(current ?? LaunchSettings(), agent: agent, catalog: catalog) }
        var parts: [String] = []
        switch shownModel {
        case .standard: break
        case .named(let name): parts.append(modelName(name))
        case .other where LaunchSettings.validModel(typedModel): parts.append(modelName(typedModel))
        case .other: break
        }
        if let shownEffort { parts.append(Self.effortName(shownEffort)) }
        if let shownMode, !modes.isEmpty { parts.append(PermissionModes.name(shownMode, agent: agent)) }
        return parts.isEmpty ? Self.defaultName(awaited: awaitsDefaults) : parts.joined(separator: " · ")
    }

    /// Default, as the pickers name it: while the Mac is still to say what it is, "…".
    var defaultName: String { Self.defaultName(awaited: awaitsDefaults) }

    private static func defaultName(awaited: Bool) -> String {
        awaited ? "…" : String(localized: "Default", comment: "Launch settings")
    }

    /// Takes what `host` says the agent runs with in `path` when nothing is chosen.
    @MainActor mutating func use(defaultsOf host: HostConnection, path: String?) {
        defaults = host.defaults(agent, path: path)
        awaitsDefaults = host.awaitsDefaults(agent, path: path)
    }

    static func summary(_ settings: LaunchSettings, agent: Agent, catalog: [AgentModel] = []) -> String {
        guard !settings.isDefault else { return String(localized: "Default", comment: "Launch settings") }
        var parts: [String] = []
        if let model = settings.model { parts.append(catalog.first { $0.model == model }?.name ?? modelName(model)) }
        if let effort = settings.effort { parts.append(effortName(effort)) }
        if let mode = settings.mode { parts.append(PermissionModes.name(mode, agent: agent)) }
        return parts.joined(separator: " · ")
    }

    /// A model's name as shown without a catalog entry: as it is.
    static func modelName(_ model: String) -> String { model }

    static func effortName(_ effort: String) -> String {
        switch effort {
        case "none": String(localized: "None", comment: "Effort level")
        case "minimal": String(localized: "Minimal")
        case "low": String(localized: "Low", comment: "Effort level")
        case "medium": String(localized: "Medium", comment: "Effort level")
        case "high": String(localized: "High", comment: "Effort level")
        case "xhigh": String(localized: "Extra High", comment: "Effort level")
        case "max": String(localized: "Max", comment: "Effort level")
        case "ultra": String(localized: "Ultra", comment: "Effort level")
        case "persistent": String(localized: "Persistent", comment: "Effort level: keeps working on long-running tasks")
        default: effort
        }
    }
}

/// The agent last picked in New session, which the next one starts with, on any Mac.
enum LastAgent {
    private static let key = "newSessionAgent"

    /// Claude Code until one was picked, and for one New session doesn't offer.
    static func read(in defaults: UserDefaults = .standard) -> Agent {
        #if DEBUG
        // The screenshots start the same each time.
        if Demo.current != nil { return .claude }
        #endif
        return defaults.string(forKey: key) == Agent.codex.rawValue ? .codex : .claude
    }

    static func picked(_ agent: Agent, in defaults: UserDefaults = .standard) {
        defaults.set(agent.rawValue, forKey: key)
    }
}

/// The settings last launched with, for each agent: New session starts from them.
nonisolated extension LaunchSettings: KeptForHost {
    static func key(agent: Agent) -> String { "launchSettings." + agent.rawValue }

    static func remembered(for agent: Agent, in defaults: UserDefaults = .standard) -> LaunchSettings {
        stored(key(agent: agent), in: defaults) ?? LaunchSettings()
    }

    static func remember(_ settings: LaunchSettings, for agent: Agent, in defaults: UserDefaults = .standard) {
        store(settings.isDefault ? nil : settings, key(agent: agent), in: defaults)
    }
}

extension HostConnection {
    /// Asks the Mac for `session`'s slash commands (`commands.list`). A Mac too old for it
    /// (`unsupported`) gets the device's own built-ins (`SlashCommand.fallback`).
    func loadCommands(_ session: SessionModel) async {
        guard state == .online, session.commandsState != .loading else { return }
        session.commandsLoading()
        do {
            let result = try await send(.commandsList(session: session.id))
            session.commandsLoaded(SlashCommand.list(data: result.data))
        } catch let failed as CommandFailed where failed.code == "unsupported" {
            session.commandsLoaded(SlashCommand.fallback(launched: session.summary.surface == .launched), unsupported: true)
        } catch {
            session.commandsFailed(error.userText)
        }
    }
}
