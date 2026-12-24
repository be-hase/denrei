import DenreiKit
import Foundation

// Where a launched Claude Code conversation is, and Open on Mac
// (docs/spec/07-ios-app.md#opening-it-at-the-mac): the Mac's denrei runs it, or something at the
// Mac has it, and instructions wait for that.

/// Where a launched Claude Code conversation is, as the Mac says (`launch.held`).
enum ConversationPlace: String {
    /// The Mac's denrei runs it.
    case daemon
    /// The Mac's denrei is letting go of its Claude Code, which is ending.
    case releasing
    /// Nothing runs it: the next instruction starts it again.
    case released
    /// Something at the Mac has it, a terminal or the Claude app: instructions wait.
    case mac
    /// A Claude Code process the Mac's denrei ran before it restarted may still run it, and
    /// couldn't be ended: nothing runs it here until it is gone.
    case leftover
}

extension AtMac {
    /// What a list says of a conversation it has.
    static func label(_ mac: AtMac?) -> String {
        if let mac, mac.place == .codexApp || mac.place == .codex {
            return switch (mac.app, mac.working) {
            case (let app?, false): String(localized: "Open in the \(app) App")
            case (let app?, true): String(localized: "Working in the \(app) App")
            case (nil, false): String(localized: "Open in Another Codex")
            case (nil, true): String(localized: "Working in Another Codex")
            }
        }
        if mac?.state == .waiting { return String(localized: "Waiting at the Mac") }
        return mac?.working == true ? String(localized: "Working at the Mac") : String(localized: "Open at the Mac")
    }
}

extension SessionModel {
    /// Where its conversation is: nil for Codex, for a session not launched from a device,
    /// and from a Mac that doesn't say (one that doesn't run device sessions itself).
    var held: ConversationPlace? { summary.launchHeld.flatMap(ConversationPlace.init) }

    /// Something at the Mac has it: the Mac queues instructions (`queued_at_mac`) meanwhile.
    var openAtMac: Bool { held == .mac && summary.section != .ended }

    /// What has it at the Mac; nil when nothing does, and from a Mac that doesn't say.
    var atMac: AtMac? { held == .mac ? summary.launchMac : nil }

    /// The other Codex at the Mac that has its thread, an app's say: nothing can be sent to it
    /// here meanwhile, but this device can go on in a copy (docs/spec/07-ios-app.md#going-on-in-a-copy).
    var elsewhere: AtMac? {
        guard summary.agent == .codex, summary.section != .ended, let mac = summary.launchMac, mac.copy else { return nil }
        return mac
    }

    /// Its Codex thread is archived: nothing goes on in it until it is taken out of the archive,
    /// which this device can do.
    var archived: Bool { summary.launchArchived && summary.section != .ended }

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
        // Open there already, or held by a process left from before a restart: nothing opens it.
        guard let id = conversationID, held != .mac, held != .leftover else { return nil }
        // Nothing was said in it yet: there is nothing to open.
        if summary.turn == .idle, unbegun { return nil }
        if endable(in: host) { return "denrei resume \(id)" }
        guard held == .released, host.state == .online else { return nil }
        if let hint = summary.attachHint, !hint.isEmpty { return hint }
        return "claude --resume \(id)"
    }

    /// How the command opens the conversation at the Mac.
    enum OpeningAtMac {
        /// It goes on there: a Claude Code conversation is in one place at a time. Also what is
        /// said while it isn't known which of the others a Codex session is.
        case there
        /// There too, at the same time: a Codex thread the Mac's denrei runs on the Codex
        /// app-server the terminal uses.
        case besides
        /// There once it has been ended here: denrei for Mac 0.1.4 and older run a `codex exec`
        /// for each turn, which the terminal knows nothing of.
        case onceEnded
    }

    /// A Mac that resumes Codex's conversations (`launch.models` `resume`) runs them on the
    /// app-server; one that answered and doesn't is an older one.
    func openingAtMac(in host: HostConnection) -> OpeningAtMac {
        guard summary.agent == .codex else { return .there }
        if host.resumeAgents.contains(.codex) { return .besides }
        return host.models[.codex] == nil ? .there : .onceEnded
    }

    /// Whether the command hands the conversation over at the Mac (`denrei resume`), so the
    /// denrei menu on the Mac does the same.
    func handsOverAtMac(in host: HostConnection) -> Bool {
        commandAtMac(in: host)?.hasPrefix("denrei resume ") == true
    }
}
