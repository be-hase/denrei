import Foundation
import RCAKit

// Launching sessions from this device (docs/spec/05-protocol.md#launching): over a channel
// only, never through the outbox or a sealed push.

extension HostConnection {
    /// One page of the directories `agent` was used in, newest first.
    func candidates(agent: Agent, query: String?, cursor: String?) async throws -> LaunchCandidates {
        let query = query.flatMap { $0.isEmpty ? nil : $0 }
        let result = try await send(.launchCandidates(agent: agent, query: query, cursor: cursor))
        return LaunchCandidates(data: result.data)
    }

    /// Starts `agent` in `candidate`; the launch id. What happens next arrives as
    /// `launch.updated` events (`launches`). Sent again with the same `commandID` (after a
    /// timeout, say), it starts nothing more and gets the same id.
    func launch(
        agent: Agent, in candidate: LaunchCandidate, worktree: Bool, prompt: String, commandID: String = UUIDv7.make()
    ) async throws -> String {
        let result = try await send(
            .launchStart(agent: agent, path: candidate.path, worktree: worktree && candidate.git,
                         prompt: prompt.isEmpty ? nil : prompt),
            commandID: commandID)
        guard case .object(let data)? = result.data, case .string(let id)? = data["launch"] else {
            throw CommandFailed(code: "bad_response", message: String(localized: "The Mac didn't say which launch it started."))
        }
        // Until its first event comes, it is starting.
        noteLaunch(Launch(id: id, agent: agent, path: candidate.path, worktree: worktree && candidate.git, state: .starting))
        return id
    }

    /// Ends a launched session.
    func end(session: String) async throws {
        try await send(.sessionEnd(.session(session)))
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
        // Once its launch has ended, it is on its way out.
        if let launch = summary.launchID.flatMap({ host.launches[$0] }) ?? host.launch(of: id) { return launch.active }
        return true
    }
}

/// What the user is told when the Mac refuses a launch command.
enum LaunchRefusal {
    static func text(_ error: any Error) -> String {
        guard let failed = error as? HostConnection.CommandFailed else { return String(describing: error) }
        let base: String? = switch failed.code {
        case "not_found": String(localized: "That directory is no longer one this agent was used in. Pick another from the list.")
        case "bad_request": String(localized: "Worktree needs a directory in a Git repository.")
        case "unsupported": String(localized: "This Mac can't take images with a new session yet. Send them once it has started.")
        case "stale": String(localized: "The request took too long to reach the Mac. Try again.")
        case "limit": String(localized: "Too many launched sessions are running on the Mac. End one first.")
        case "not_launched": String(localized: "Only sessions started from a device can be ended here. End this one at the Mac.")
        case "no_session": String(localized: "The Mac doesn't know that session or launch any more.")
        case "not_allowed": String(localized: "Launches can only be sent while connected to the Mac.")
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
        guard agent == .claude, let reason, reason.localizedCaseInsensitiveContains("not trusted") else { return nil }
        return String(localized: "Once \(agent.displayName) trusts the folder on the Mac, launch again from here.")
    }
}
