import DenreiKit
import Foundation

// Where a launched Claude Code conversation is, and Open on Mac
// (docs/spec/07-ios-app.md#opening-it-at-the-mac): the Mac's denrei runs it, or it is open in a
// terminal at the Mac, where instructions wait for it to be closed.

/// Where a launched Claude Code conversation is, as the Mac says (`launch.held`).
enum ConversationPlace: String {
    /// The Mac's denrei runs it.
    case daemon
    /// The Mac's denrei is letting go of its Claude Code, which is ending.
    case releasing
    /// Nothing runs it: the next instruction starts it again.
    case released
    /// Open in a terminal at the Mac: instructions wait until it is closed there.
    case mac
    /// A Claude Code process the Mac's denrei ran before it restarted may still run it, and
    /// couldn't be ended: nothing runs it here until it is gone.
    case leftover
}

extension SessionModel {
    /// Where its conversation is: nil for Codex, for a session not launched from a device,
    /// and from a Mac that doesn't say (one that doesn't run device sessions itself).
    var held: ConversationPlace? { summary.launchHeld.flatMap(ConversationPlace.init) }

    /// Open in a terminal at the Mac: the Mac queues instructions (`queued_at_mac`) until it
    /// is closed there.
    var openAtMac: Bool { held == .mac && summary.status != .closed }

    /// The command that opens its conversation in a terminal at the Mac.
    ///
    /// A launched Claude Code session from a Mac that says where the conversation is
    /// (`launch.held`), whose launch still runs: `denrei resume` with the conversation's id.
    /// It has the Mac's denrei hand the conversation over when it runs, whatever the
    /// conversation is doing then, so it is safe at any time. Once the launch has ended,
    /// `denrei resume` doesn't list it, so Claude Code's own command, only while the Mac is
    /// connected and says nothing runs the conversation: what the app last heard may be out
    /// of date. Otherwise (Codex, sessions of an older Mac) the Mac's own hint.
    func commandAtMac(in host: HostConnection) -> String? {
        guard summary.agent == .claude, summary.surface == .launched, let held else {
            return summary.attachHint.flatMap { $0.isEmpty ? nil : $0 }
        }
        guard let id = conversationID else { return nil }
        if endable(in: host) { return "denrei resume \(id)" }
        guard held == .released, host.state == .online else { return nil }
        if let hint = summary.attachHint, !hint.isEmpty { return hint }
        return "claude --resume \(id)"
    }

    /// Whether the command hands the conversation over at the Mac (`denrei resume`), so the
    /// denrei menu on the Mac does the same.
    func handsOverAtMac(in host: HostConnection) -> Bool {
        commandAtMac(in: host)?.hasPrefix("denrei resume ") == true
    }
}
