import DenreiKit
import Foundation

/// What a device may do with a session, and what the user is told of that, as the core in Rust
/// says (docs/spec/07-ios-app.md).
struct May: Equatable {
    /// The id of the agent's conversation, which `resume` takes.
    var conversation: String?
    /// Something at the Mac has it: the Mac queues instructions (`queued_at_mac`) meanwhile.
    var openAtMac = false
    /// Another Codex at the Mac has its thread, an app's say: nothing can be sent to it here
    /// meanwhile, but this device can go on in a copy (docs/spec/07-ios-app.md#going-on-in-a-copy).
    var copy = false
    /// Its Codex thread is archived: nothing goes on in it until it is taken out of the archive,
    /// which this device can do.
    var archived = false
    /// It ended here, and something at the Mac may still have it.
    var maybeOpenAtMac = false

    /// It is launched and still runs.
    var end = false
    /// The launch that ends then; nil when this device doesn't know it: the session is ended.
    var launch: String?
    /// What its launch started couldn't be stopped, and no stop since was told.
    var stopFailed = false
    /// Ending it stops nothing at the Mac: something else there has the conversation.
    var staysAtMac = false
    /// Ending it stops or loses something, or it goes on at the Mac: it asks first.
    var endAsks = false
    fileprivate var ending: [Said] = []
    /// It is attached at the Mac (denrei for Mac 0.1.4 and older): a device disconnects it instead.
    var disconnect = false
    fileprivate var disconnecting: Said?
    /// It is in Ended, and End doesn't apply to it.
    var resume = false
    fileprivate var ended: Said?

    /// It has settings to change.
    var settings = false
    /// It takes them in place, during a turn too: Claude Code that the Mac's denrei runs.
    var settingsAnytime = false
    fileprivate var blocked: Said?

    /// The command that opens its conversation in a terminal at the Mac.
    var command: String?
    var opening = Opening.there
    /// Where `/clear` and `/new` start the new session.
    var fresh = Fresh()

    var endSays: String { ending.map(\.text).joined(separator: "\n") }
    var disconnectSays: String { disconnecting?.text ?? "" }
    /// For one in Ended, in place of what it does.
    var endedSays: String? { ended?.text }
    /// Why its settings can't be changed now.
    var settingsBlocked: String? { blocked?.text }
    /// The command hands the conversation over at the Mac (`denrei resume`), so the denrei menu
    /// on the Mac does the same.
    var handsOver: Bool { command?.hasPrefix("denrei resume ") == true }

    /// How the command opens the conversation at the Mac.
    enum Opening: String, Decodable {
        /// It goes on there: a Claude Code conversation is in one place at a time. Also what is
        /// said while it isn't known which of the others a Codex session is.
        case there
        /// There too, at the same time: a Codex thread the Mac's denrei runs on the Codex
        /// app-server the terminal uses.
        case besides
        /// There once it has been ended here: denrei for Mac 0.1.4 and older run a `codex exec`
        /// for each turn, which the terminal knows nothing of.
        case onceEnded = "once_ended"
    }

    /// The directory, and whether in a new worktree.
    struct Fresh: Equatable, Decodable {
        var path = ""
        var worktree = false
    }
}

extension May: Decodable {
    init(from decoder: any Decoder) throws {
        let o = try CoreObject(decoder)
        conversation = try o.some("conversation")
        openAtMac = try o.on("open_at_mac")
        copy = try o.on("copy")
        archived = try o.on("archived")
        maybeOpenAtMac = try o.on("maybe_open_at_mac")
        end = try o.on("end")
        launch = try o.some("launch")
        stopFailed = try o.on("stop_failed")
        staysAtMac = try o.on("stays_at_mac")
        endAsks = try o.on("end_asks")
        ending = try o.list("end_says")
        disconnect = try o.on("disconnect")
        disconnecting = try o.some("disconnect_says")
        resume = try o.on("resume")
        ended = try o.some("ended_says")
        settings = try o.on("settings")
        settingsAnytime = try o.on("settings_anytime")
        blocked = try o.some("settings_blocked")
        command = try o.some("command")
        opening = try o("opening")
        fresh = try o("fresh")
    }
}
