import DenreiKit
import Foundation

// Where a launched Claude Code conversation is, and Continue at Mac
// (docs/spec/07-ios-app.md#continuing-at-the-mac): the Mac's denrei runs it, is letting go of
// it, has let go of it, or it is open at the Mac; `session.release` lets go of it so it can go
// on there.

/// Where a launched Claude Code conversation is, as the Mac says (`launch.held`).
enum ConversationPlace: String {
    /// The Mac's denrei runs it.
    case daemon
    /// The Mac's denrei is letting go of it: its Claude Code is ending. It isn't free to open
    /// at the Mac until it has.
    case releasing
    /// Nothing runs it: the next instruction starts it again, a little slower.
    case released
    /// Open at the Mac: instructions are refused until it is closed there.
    case mac
    /// A Claude Code process the Mac's denrei ran before it restarted may still run it, and
    /// couldn't be ended: nothing runs it here or opens it at the Mac until it is gone.
    case leftover
}

extension SessionModel {
    /// Where its conversation is: nil for Codex, for a session not launched from a device,
    /// and from a Mac that doesn't say (one that doesn't run device sessions itself).
    var held: ConversationPlace? { summary.launchHeld.flatMap(ConversationPlace.init) }

    /// Open at the Mac: the Mac refuses instructions (`at_mac`) until it is closed there.
    var openAtMac: Bool { held == .mac && summary.status != .closed }

    /// Whether Continue at Mac applies: a launched Claude Code session under remote control
    /// whose conversation the Mac's denrei has, is letting go of, or has let go of. Only a Mac
    /// that says where the conversation is (`launch.held`) takes `session.release`, so an
    /// older one offers Open on Mac alone.
    var continuableAtMac: Bool {
        summary.agent == .claude && summary.surface == .launched && summary.status != .closed && summary.rc
            && held != nil && held != .mac && held != .leftover && conversationID != nil
    }

    /// Nothing on the Mac runs its conversation, so it can be opened there. Not while it is
    /// open there already: opening it again would have two processes write it.
    var freeAtMac: Bool { held == .released }

    /// The command that opens its conversation at the Mac: the Mac's (`attach_hint`), else
    /// Claude Code's own. Only while the Mac says it is free: while the Mac's denrei (or a
    /// process it couldn't end) runs it, or it is open at the Mac, opening it would have two
    /// processes write one conversation.
    var commandAtMac: String? {
        if let held, held != .released { return nil }
        if let hint = summary.attachHint, !hint.isEmpty { return hint }
        guard summary.agent == .claude, freeAtMac, let id = conversationID else { return nil }
        return "claude --resume \(id)"
    }

    /// The command that opens its conversation at the Mac, while the connection to the Mac is
    /// live. When the Mac says where the conversation is (`launch.held`), what the app last
    /// heard may be out of date once the connection is lost: a command shown then could open
    /// a conversation another device has taken up again.
    func commandAtMac(online: Bool) -> String? { held != nil && !online ? nil : commandAtMac }

    /// The command Continue at Mac shows: only while the connection is live and the session
    /// says nothing on the Mac runs the conversation (as it is now, never as an earlier answer
    /// said).
    func commandToContinueAtMac(online: Bool) -> String? { online && freeAtMac ? commandAtMac : nil }

    /// Asking to let go would wait for a turn: one runs, awaits an approval or is stopping.
    var releaseWaitsForTurn: Bool { held == .daemon && summary.turn != .idle }
}

/// What `session.release` answered: let go of already, or still to be once its Claude Code
/// has ended (at once, or when the turn ends). The command that continues the conversation at
/// the Mac comes from the session as it is (`commandToContinueAtMac(online:)`), never from this answer:
/// the conversation may have been taken up again since.
struct Release: Equatable {
    enum When: Equatable {
        /// Let go of.
        case now
        /// Its Claude Code is ending.
        case soon
        /// When the turn under way ends.
        case afterTurn
    }

    var when: When

    init(_ result: CommandResult) {
        var held: String?
        if case .object(let data)? = result.data, case .string(let h)? = data["held"] { held = h }
        switch (result.message?.code, held) {
        case (_, "released"?), (_, "mac"?), ("released"?, nil):
            when = .now
        case ("release_after_turn"?, _):
            when = .afterTurn
        default:
            when = .soon
        }
    }

    init(when: When) {
        self.when = when
    }
}

extension HostConnection {
    /// Has the Mac let go of `session`'s conversation, to go on at the Mac: at once when it
    /// is idle, else when its turn ends, or at once with `interrupt`, which stops the turn.
    func release(_ session: SessionModel, interrupt: Bool) async throws -> Release {
        let result = try await send(.sessionRelease(session: session.id, interrupt: interrupt))
        return Release(result)
    }
}
