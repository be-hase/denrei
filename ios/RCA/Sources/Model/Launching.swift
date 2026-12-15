import Foundation
import RCAKit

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

    init(agent: Agent, candidate: LaunchCandidate, worktree: Bool, prompt: String, attachments: [String] = []) {
        self.agent = agent
        self.candidate = candidate
        self.worktree = worktree && candidate.git
        self.prompt = prompt
        self.attachments = attachments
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
        reason = launch.reason
        self.at = at
        self.inferred = inferred ? true : nil
    }

    var launch: Launch {
        Launch(id: id, agent: Agent(rawValue: agent), path: path, worktree: worktree, state: .failed, device: device,
               reason: reason)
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
            && prompt == other.prompt && attachments == other.attachments
    }
}

extension LaunchRequest: Codable {
    private enum Keys: String, CodingKey { case agent, path, name, git, worktree, prompt, attachments }

    init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        let candidate = LaunchCandidate(
            name: try c.decode(String.self, forKey: .name), path: try c.decode(String.self, forKey: .path),
            lastUsed: 0, git: try c.decode(Bool.self, forKey: .git))
        self.init(
            agent: Agent(rawValue: try c.decode(String.self, forKey: .agent)), candidate: candidate,
            worktree: try c.decode(Bool.self, forKey: .worktree), prompt: try c.decode(String.self, forKey: .prompt),
            attachments: try c.decodeIfPresent([String].self, forKey: .attachments) ?? [])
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
    }
}

extension HostConnection {
    /// One page of the directories `agent` was used in, newest first.
    func candidates(agent: Agent, query: String?, cursor: String?) async throws -> LaunchCandidates {
        let query = query.flatMap { $0.isEmpty ? nil : $0 }
        let result = try await send(.launchCandidates(agent: agent, query: query, cursor: cursor))
        return LaunchCandidates(data: result.data)
    }

    static func command(_ request: LaunchRequest) -> Command.Op {
        .launchStart(agent: request.agent, path: request.candidate.path, worktree: request.worktree,
                     prompt: request.prompt.isEmpty ? nil : request.prompt, attachments: request.attachments)
    }

    /// Whether `request` fits in one channel message.
    static func fits(_ request: LaunchRequest) -> Bool {
        let json = try? JSONEncoder().encode(Command(command(request)))
        return (json?.count ?? .max) <= Channel.maxPlaintext
    }

    /// Starts `request`; the launch id. What happens next arrives as `launch.updated`
    /// events (`launches`). Sent again with the same `commandID` (`resent`, after a timeout
    /// say), it starts nothing more and gets the same id.
    func launch(
        _ request: LaunchRequest, commandID: String = UUIDv7.make(), sentAt: Date = .now, resent: Bool = false,
        handedOff: @escaping @MainActor () -> Void = {}
    ) async throws -> String {
        let result = try await send(Self.command(request), commandID: commandID, sentAt: sentAt, handedOff: handedOff)
        guard let id = Self.launchID(result) else {
            throw CommandFailed(code: "bad_response", message: String(localized: "The Mac didn't say which launch it started."))
        }
        acceptedLaunch(
            Launch(id: id, agent: request.agent, path: request.candidate.path, worktree: request.worktree, state: .starting),
            resent: resent)
        return id
    }

    static func launchID(_ result: CommandResult) -> String? {
        guard case .object(let data)? = result.data, case .string(let id)? = data["launch"] else { return nil }
        return id
    }

    /// Ends a launched session.
    func end(session: String) async throws {
        try await send(endCommand(session: session))
    }

    /// End for a launched session: by its launch when what that started couldn't be stopped
    /// (the session may have left the launch since), otherwise by the session.
    func endCommand(session: String) -> Command.Op {
        if let launch = sessions[session]?.summary.launchID ?? launch(of: session)?.id, stopFailures.contains(launch) {
            return .sessionEnd(.launch(launch))
        }
        return .sessionEnd(.session(session))
    }

    /// Cancels a launch still starting, or ends the session of one that is bound.
    func end(launch: String) async throws {
        try await send(.sessionEnd(.launch(launch)))
    }

    /// The launch that started `session`, if this device knows it.
    func launch(of session: String) -> Launch? {
        launches.values.first { $0.session == session }
    }
}

extension SessionModel {
    /// A launched session still running, which a device may end.
    func endable(in host: HostConnection) -> Bool {
        guard summary.surface == .launched, summary.status != .closed else { return false }
        // Its stop failed: End tries again.
        if stopFailed(in: host) { return true }
        // Once its launch has ended, it is on its way out.
        if let launch = summary.launchID.flatMap({ host.launches[$0] }) ?? host.launch(of: id) { return launch.active }
        return true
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

        init?(_ op: RCAKit.Command.Op) {
            switch op {
            case .launchCandidates: self = .candidates
            case .launchStart: self = .start
            case .sessionEnd: self = .end
            default: return nil
            }
        }
    }

    static func text(_ error: any Error, for kind: Kind) -> String {
        guard let failed = error as? HostConnection.CommandFailed else { return String(describing: error) }
        let base: String? = switch (failed.code, kind) {
        case ("not_found", .start):
            String(localized: "That directory is no longer one this agent was used in. Pick another from the list.")
        case ("not_found", _): String(localized: "The Mac doesn't know that agent.")
        case ("bad_request", .start): String(localized: "Worktree needs a directory in a Git repository.")
        case ("bad_request", .candidates):
            String(localized: "The Mac's list of directories changed meanwhile. It is loaded again from the start.")
        case ("bad_request", .end): String(localized: "The Mac couldn't read which session to end.")
        case ("unsupported", _): String(localized: "This Mac can't take images with a new session yet. Send them once it has started.")
        case ("stale", _): String(localized: "The request took too long to reach the Mac. Try again.")
        case ("limit", _): String(localized: "Too many launched sessions are running on the Mac. End one first.")
        case ("not_launched", _): String(localized: "Only sessions started from a device can be ended here. End this one at the Mac.")
        case ("no_session", _): String(localized: "The Mac doesn't know that session or launch any more.")
        case ("not_allowed", _): String(localized: "Launches can only be sent while connected to the Mac.")
        case ("bad_attachment", _):
            String(localized: "The Mac couldn't use the images as uploaded. Try again to upload them anew.")
        case ("too_large", _): String(localized: "The first prompt is too long to send. Shorten it and launch again.")
        default: nil
        }
        guard let base else { return failed.description }
        // The Mac's own words, when they add something (the limit's count, say).
        if let message = failed.message, !message.isEmpty { return base + "\n(" + message + ")" }
        return base
    }

    /// What to do about a failed launch, beside its reason: Claude Code refuses to start in a
    /// directory whose workspace trust wasn't accepted, and the reason says how to accept it.
    static func advice(agent: Agent, reason: String?) -> String? {
        guard agent == .claude, let reason, reason.localizedCaseInsensitiveContains("workspace not trusted") else { return nil }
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
        if editing { out.editing = true }
        return out
    }
}
