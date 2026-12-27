import Foundation

// Text for the user, in the app's language (Localizable.xcstrings). An error's `description`
// stays English, for the log; what the screen shows is its `userText`.

extension Error {
    /// What the user is told about this error: its `errorDescription` when it has one, or
    /// the system's words for it.
    public var userText: String {
        (self as? any LocalizedError)?.errorDescription ?? localizedDescription
    }
}

extension ConnectionError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .notFound: String(localized: "The Mac wasn't found on the local network.", bundle: .module)
        case .notConnected: String(localized: "Not connected to the Mac.", bundle: .module)
        case .disconnected: String(localized: "The Mac closed the connection.", bundle: .module)
        case .timeout: String(localized: "The Mac didn't answer in time.", bundle: .module)
        case .network(let why): String(localized: "Network error: \(Self.reason(why))", bundle: .module)
        // An abort is cleartext: only a reason the Mac gives is shown, never the text itself.
        case .channel(.aborted(let why)):
            if let known = Self.refusalReason(why) {
                String(localized: "The Mac refused: \(known)", bundle: .module)
            } else {
                String(localized: "The connection was refused.", bundle: .module)
            }
        case .channel(.notResumed(let why)):
            if let known = Self.refusalReason(why) {
                String(localized: "The Mac didn't take the connection up again: \(known)", bundle: .module)
            } else {
                String(localized: "The Mac didn't take the connection up again.", bundle: .module)
            }
        case .channel(.tooLarge): String(localized: "Too large to send.", bundle: .module)
        case .channel: String(localized: "The secure connection to the Mac failed.", bundle: .module)
        case .unexpected(let what): String(localized: "Something went wrong: \(Self.reason(what))", bundle: .module)
        case .pairingRefused(let why): String(localized: "Not paired: \(why.localized ?? Self.reason(why.english))", bundle: .module)
        case .pairingCancelled: String(localized: "Cancelled on the Mac.", bundle: .module)
        case .unpaired: String(localized: "This Mac removed this device.", bundle: .module)
        case .closed: String(localized: "The connection was closed.", bundle: .module)
        case .noAnswer: String(localized: "The Mac didn't answer over the internet.", bundle: .module)
        case .noDirectPath: String(localized: "This network can't connect directly to the Mac.", bundle: .module)
        case .relay(let error): error.errorDescription
        case .outdated(.app): String(localized: "Update Denrei on this iPhone.", bundle: .module)
        case .outdated(.mac(let name?)): String(localized: "Update Denrei for Mac on \(name).", bundle: .module)
        case .outdated(.mac(nil)): String(localized: "Update Denrei for Mac.", bundle: .module)
        case .macRefused(let why): String(localized: "The Mac refused: \(why.userText)", bundle: .module)
        case .hubUnreachable(let hub, let mac):
            String(localized: "\(hub) couldn't reach \(mac). Connect to \(mac) on its network once, so the app learns its address.", bundle: .module)
        case .hubBusy(let hub): String(localized: "\(hub) is busy with other connections.", bundle: .module)
        case .hubUnlinked: String(localized: "This Mac is no longer reached through another Mac.", bundle: .module)
        }
    }

    /// The reason in an error, in the app's language when it is one of this package's own.
    /// Any other (the system's, already in the device's language, or the Mac's) is given as
    /// it is.
    public static func reason(_ why: String) -> String {
        switch why {
        case LocalBrowser.deniedMessage:
            String(localized: "local network access is off for Denrei", bundle: .module)
        case Reason.busy: String(localized: "the Mac is busy with other connections", bundle: .module)
        case Reason.revoked: String(localized: "this device was removed at the Mac", bundle: .module)
        case Reason.codeClosed:
            String(localized: "the pairing code has been used or has expired; show a new one", bundle: .module)
        case Reason.codeSent:
            String(localized: "this pairing code was already sent to the Mac; start pairing again on the Mac and scan the new code", bundle: .module)
        case Reason.interrupted:
            String(localized: "pairing was interrupted; start pairing again on the Mac and scan the new code", bundle: .module)
        case Reason.refused: String(localized: "the Mac said no", bundle: .module)
        case Reason.pairAgain:
            String(localized: "this Mac can't be found on the local network until it is paired again", bundle: .module)
        case Reason.networkChanged: String(localized: "the network changed", bundle: .module)
        case Reason.pathLost: String(localized: "the internet path was lost", bundle: .module)
        case Reason.shortRead: String(localized: "the connection ended in the middle of a message", bundle: .module)
        case Reason.slowLocal, Reason.slowInternet:
            String(localized: "the connection is too slow to keep up", bundle: .module)
        case Reason.tooManyAttempts: String(localized: "too many internet attempts at once", bundle: .module)
        case Reason.rtcConfig: String(localized: "the internet path can't start", bundle: .module)
        case Reason.noKeys: String(localized: "this device's keys can't be read", bundle: .module)
        case Reason.noGrant, SealedMessage.Failure.noEnrollment.description:
            String(localized: "connect to the Mac on the local network once first", bundle: .module)
        case Reason.unstored: String(localized: "this device couldn't store the Mac's details", bundle: .module)
        case Reason.hubRemoved: String(localized: "the Mac it's reached through removed this device", bundle: .module)
        // The Mac's own, as denrei on the Mac words them; any other is shown as it came.
        case "this device is not paired": String(localized: "this device is not paired", bundle: .module)
        // Its words as the daemon sends them; the screen says where to start pairing.
        case "no pairing is waiting; run denrei pair":
            String(localized: "no pairing is waiting", bundle: .module)
        case "another device is pairing": String(localized: "another device is pairing", bundle: .module)
        case Reason.expired: String(localized: "the pairing timed out", bundle: .module)
        default: why
        }
    }

    /// The reason of a handshake or resumption abort, in the app's language, if it is one
    /// that denrei on the Mac gives (or this package, for a revoked device); `nil` for any
    /// other. An abort is cleartext and unauthenticated, so anyone on the network could have
    /// sent it: its text is never shown as it came.
    public static func refusalReason(_ why: String) -> String? {
        switch outdated(abort: why) {
        case .app?: return String(localized: "this iPhone's Denrei is too old", bundle: .module)
        case .mac?: return String(localized: "Denrei for Mac is too old", bundle: .module)
        case nil: break
        }
        return switch why {
        case Reason.revoked, "this device is not paired", "no pairing is waiting; run denrei pair",
             "another device is pairing":
            reason(why)
        default: nil
        }
    }

    /// The reasons this package gives that a user may well meet, in English for the log.
    public enum Reason {
        static let busy = "the Mac is busy with other connections"
        static let revoked = "this device was removed at the Mac"
        static let codeClosed = "the pairing code has been used or has expired; show a new one"
        static let codeSent = "this pairing code was already sent to the Mac; start pairing again on the Mac and scan the new code"
        static let interrupted = "pairing was interrupted; start pairing again on the Mac and scan the new code"
        static let refused = "the daemon refused"
        static let expired = "the pairing timed out"
        static let pairAgain = "this Mac can't be found on the local network until it is paired again"
        public static let networkChanged = "the network changed"
        static let pathLost = "the internet path was lost"
        static let shortRead = "a short read"
        static let slowLocal = "the connection does not take frames fast enough"
        static let slowInternet = "the internet path does not take frames fast enough"
        static let tooManyAttempts = "too many internet attempts at once"
        static let rtcConfig = "the internet path can't start (denrei-rtc refused its configuration)"
        public static let noKeys = "no device keys"
        static let noGrant = "the Mac hasn't given this device a grant for the relay yet"
        public static let unstored = "this device couldn't store the Mac's details"
        static let hubRemoved = "the hub removed this device"
    }
}

extension RelayError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .badURL: String(localized: "The gateway's URL isn't valid.", bundle: .module)
        case .offline:
            String(localized: "The Mac isn't reachable over the internet. Check that Denrei for Mac is running and the Mac is awake.", bundle: .module)
        case .noReply: String(localized: "The Mac didn't reply in time.", bundle: .module)
        case .replayed: String(localized: "The gateway refused a repeated request.", bundle: .module)
        case .rateLimited(let after):
            String(localized: "The gateway asks to wait \(Self.wait(after)) before trying again.", bundle: .module)
        case .tooLarge: String(localized: "Too large to send over the internet.", bundle: .module)
        // The gateway's reason is English: it goes to the log (`description`) only.
        case .refused(let status, _): String(localized: "The gateway refused (\(status)).", bundle: .module)
        case .network: String(localized: "The gateway can't be reached.", bundle: .module)
        case .malformed: String(localized: "The gateway's answer couldn't be read.", bundle: .module)
        }
    }

    /// Seconds as "2 minutes, 30 seconds", in the device's language.
    private static func wait(_ seconds: UInt64) -> String {
        Duration.seconds(Int64(clamping: seconds)).formatted(.units(allowed: [.hours, .minutes, .seconds], width: .wide))
    }
}

extension PairingLink.ParseError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .notAPairingLink: String(localized: "This is not a Denrei pairing link.", bundle: .module)
        case .unsupportedVersion:
            String(localized: "This pairing link is for a newer version of Denrei. Update the app.", bundle: .module)
        case .missing, .invalid, .hostMismatch:
            String(localized: "This pairing link is damaged. Copy it again, or scan the QR code.", bundle: .module)
        }
    }
}

extension AttachmentTransfer.Failure: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case let .refused(code, message):
            String(localized: "The Mac refused the image: \(message?.userText ?? code)", bundle: .module)
        case .badAnswer: String(localized: "The Mac's answer couldn't be read.", bundle: .module)
        case .checksum: String(localized: "The image didn't arrive intact.", bundle: .module)
        }
    }
}

extension ImagePreparation.Failure: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .unreadable: String(localized: "This image can't be read.", bundle: .module)
        case .tooLarge: String(localized: "Too large to send, even made smaller (at most 10 MB).", bundle: .module)
        }
    }
}

extension ShareQueue.Failure: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .full: String(localized: "Too many shared instructions wait to be sent.", bundle: .module)
        case .unwritable: String(localized: "The instruction couldn't be stored on this device.", bundle: .module)
        }
    }
}

extension SharedFileError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .unreadable, .invalid: String(localized: "A file of the app's couldn't be read.", bundle: .module)
        case .full: String(localized: "Too many shared instructions wait to be sent.", bundle: .module)
        }
    }
}

extension OutboxEntry {
    /// What the command does, for the user.
    public var userText: String {
        if summary == Self.sharedSummary { return String(localized: "Shared instruction", bundle: .module) }
        guard let command = try? JSONDecoder().decode(JSONValue.self, from: json), case .object(let o) = command else {
            return summary
        }
        switch (o["op"]?.text, o["decision"]?.text) {
        case ("approval.decide", "allow"):
            return tool.map { String(localized: "Allow \($0)", bundle: .module) } ?? summary
        case ("approval.decide", "allow_session"):
            return tool.map { String(localized: "Allow \($0) for this session", bundle: .module) } ?? summary
        case ("approval.decide", "deny"):
            return tool.map { String(localized: "Deny \($0)", bundle: .module) } ?? summary
        case ("prompt.send", _): return String(localized: "Reply", bundle: .module)
        case ("turn.stop", _): return String(localized: "Stop", bundle: .module)
        default: return summary
        }
    }
}

/// What denrei on the Mac writes for the user: its English (`message`, `reason`, `text`), and
/// what that says by code, with its values (`detail`, docs/spec/05-protocol.md#text-codes).
/// A code this version knows is shown in the app's language; any other text as it came, like
/// what an agent or a tool wrote.
public struct MacText: Hashable, Sendable {
    public var english: String
    public var detail: JSONValue?

    public init(_ english: String, detail: JSONValue? = nil) {
        self.english = english
        self.detail = detail
    }

    /// In the app's language when this version knows its code, otherwise its English.
    public var userText: String { localized ?? english }

    /// In the app's language, if this version knows its code.
    public var localized: String? { detail.flatMap(Self.resource).map { String(localized: $0) } }

    /// The code, if it has one.
    public var code: String? {
        guard case .object(let d)? = detail, case .string(let code)? = d["code"] else { return nil }
        return code
    }

    /// Where the texts of the codes are.
    public static var bundle: Bundle { .module }

    static let kit = LocalizedStringResource.BundleDescription.atURL(Bundle.module.bundleURL)

    /// The catalog's string for a detail, with its values; `nil` for a code this version
    /// doesn't know, or one without the values it takes.
    static func resource(_ detail: JSONValue) -> LocalizedStringResource? {
        guard case .object(let d) = detail, case .string(let code)? = d["code"] else { return nil }
        if let fixed = fixed(code) { return fixed }
        func string(_ key: String) -> String? {
            if case .string(let s)? = d[key] { s } else { nil }
        }
        func count(_ key: String) -> Int? {
            if case .integer(let n)? = d[key] { Int(exactly: n) } else { nil }
        }
        // A reason inside: the Mac's English when it has no code, else by its own code.
        func reason(_ key: String = "reason") -> String? {
            switch d[key] {
            case .string(let s)?: s
            case let inner?: resource(inner).map { String(localized: $0) }
            case nil: nil
            }
        }
        let kit = kit
        switch code {
        case "queued_behind":
            guard let n = count("position") else { return nil }
            return LocalizedStringResource("queued; will be delivered when the current turn ends (\(n) in queue)", bundle: kit)
        case "queue_full":
            guard let n = count("waiting") else { return nil }
            return LocalizedStringResource("\(n) instructions are already waiting", bundle: kit)
        case "queue_full_waking":
            guard let n = count("waiting") else { return nil }
            return LocalizedStringResource(
                "\(n) instructions are already waiting; resuming the Codex session to deliver them", bundle: kit)
        case "background_done":
            guard let what = string("what") else { return nil }
            return LocalizedStringResource("A background task finished: \(what)", bundle: kit)
        case "background_stopped_for_mac":
            guard let what = string("what") else { return nil }
            return LocalizedStringResource(
                "The conversation was opened at the Mac, which stopped what ran in the background here: \(what)", bundle: kit)
        case "background_stopped_by_restart":
            guard let what = string("what") else { return nil }
            return LocalizedStringResource(
                "Denrei on the Mac restarted, which stopped what ran in the background: \(what)", bundle: kit)
        case "launches_full":
            guard let n = count("running") else { return nil }
            return LocalizedStringResource("Denrei keeps \(n) sessions at most; end one first", bundle: kit)
        case "command_not_found":
            guard let agent = string("agent"), ["claude", "codex"].contains(agent) else { return nil }
            return LocalizedStringResource("the \(agent) command wasn't found", bundle: kit)
        case "session_unsafe":
            guard let mode = string("mode").flatMap(unsafeMode) else { return nil }
            return LocalizedStringResource("the session \(mode)", bundle: kit, comment: "Why a launch failed")
        case "ended_from":
            guard let device = string("device") else { return nil }
            return LocalizedStringResource("ended from \(device)", bundle: kit)
        case "launch_ended_from":
            guard let device = string("device") else { return nil }
            return LocalizedStringResource("the launch was ended from \(device)", bundle: kit)
        case "rc_turned_off":
            guard let why = reason() else { return nil }
            return LocalizedStringResource("rc was turned off (\(why))", bundle: kit)
        case "claude_stop_failed":
            guard let why = reason() else { return nil }
            return LocalizedStringResource("claude stop: \(why)", bundle: kit)
        case "app_server_failed":
            guard let why = reason() else { return nil }
            return LocalizedStringResource("Codex's local app-server didn't start: \(why)", bundle: kit)
        case "name_taken":
            guard let name = string("name") else { return nil }
            return LocalizedStringResource("a device named \"\(name)\" is already paired", bundle: kit)
        case "unsafe_mode_off":
            guard let mode = string("mode").flatMap(unsafeMode) else { return nil }
            return LocalizedStringResource("The session \(mode), so rc was turned off.", bundle: kit)
        case "approval_at_pc":
            let why: String? = switch string("why") {
            case "too_many_waiting": String(localized: "too many requests waiting on devices", bundle: .module)
            case "too_large": String(localized: "too large to show on a device", bundle: .module)
            default: nil
            }
            guard let why, let summary = string("summary") else { return nil }
            return LocalizedStringResource("Approval needed at the Mac (\(why)): \(summary)", bundle: kit)
        case "launch_stopped":
            guard let what = string("agent").flatMap(started) else { return nil }
            return LocalizedStringResource("Denrei stopped \(what) this launch started.", bundle: kit)
        case "launch_stop_failed":
            guard let what = string("agent").flatMap(started), let why = reason() else { return nil }
            return LocalizedStringResource(
                "Denrei couldn't stop \(what) this launch started (\(why)). End tries again; it can also be ended at the Mac.",
                bundle: kit)
        case "claude_settings_kept":
            guard let why = reason() else { return nil }
            return LocalizedStringResource(
                "Claude Code couldn't restart with the new settings (\(why)). It keeps running with its previous settings.",
                bundle: kit)
        case "approval_unshown", "approval_unshown_at_mac":
            let why: String? = switch string("why") {
            case "too_many_waiting": String(localized: "too many requests waiting on devices", bundle: .module)
            case "too_large": String(localized: "too large to show on a device", bundle: .module)
            default: nil
            }
            guard let why, let summary = string("summary") else { return nil }
            return code == "approval_unshown"
                ? LocalizedStringResource("Denied a request devices can't show (\(why)): \(summary)", bundle: kit)
                : LocalizedStringResource("A request devices can't show waits at the Mac (\(why)): \(summary)", bundle: kit)
        // Sent by daemons that told devices when they let go of a conversation.
        case "let_go":
            return LocalizedStringResource("Denrei let go of the conversation; you can continue it at the Mac", bundle: kit)
        case "released":
            guard let hint = string("hint") else { return nil }
            return LocalizedStringResource(
                "Denrei let go of the conversation; continue it at the Mac with \(hint)", bundle: kit)
        case "claude_too_old":
            guard let version = string("version"), let minimum = string("minimum") else { return nil }
            return LocalizedStringResource(
                "Claude Code \(version) is older than \(minimum), the oldest Denrei runs; update Claude Code",
                bundle: kit)
        case "dir_changed":
            guard let path = string("path") else { return nil }
            return LocalizedStringResource(
                "the conversation's directory isn't the one it ran in any more (\(path)); resume it from a new session",
                bundle: kit)
        case "leftover_running":
            guard let pid = string("pid") else { return nil }
            return LocalizedStringResource(
                "a Claude Code process Denrei ran before it restarted may still run this conversation (pid \(pid)), and Denrei couldn't end it; end it at the Mac, then send again",
                bundle: kit)
        case "records_unreadable":
            return LocalizedStringResource(
                "Claude Code's session records couldn't be read, so it isn't known whether the conversation is open at the Mac", bundle: kit)
        case "claude_settings_refused":
            guard let why = reason() else { return nil }
            return LocalizedStringResource(
                "Claude Code didn't take the new settings (\(why)). It keeps running with its previous settings.", bundle: kit)
        case "interrupt_failed":
            guard let why = reason() else { return nil }
            return LocalizedStringResource("Claude Code didn't stop the turn (\(why)); it goes on", bundle: kit)
        case "claude_not_started":
            guard let why = reason() else { return nil }
            return LocalizedStringResource(
                "Claude Code didn't start (\(why)); send the instruction again to try once more", bundle: kit)
        case "claude_exited":
            guard let why = reason() else { return nil }
            return LocalizedStringResource(
                "Claude Code ended (\(why)). The next instruction starts it again.", bundle: kit)
        case "claude_settings_stopped":
            guard let why = reason(), let hint = string("hint") else { return nil }
            return LocalizedStringResource(
                "Claude Code couldn't restart with the new settings (\(why)). The session was stopped and rc is off; continue it at the Mac with \(hint).",
                bundle: kit)
        case "codex_too_old":
            guard let version = string("version"), let minimum = string("minimum") else { return nil }
            return LocalizedStringResource(
                "Codex \(version) is older than \(minimum), the oldest Denrei runs; update Codex", bundle: kit)
        case "codex_not_started":
            guard let why = reason() else { return nil }
            return LocalizedStringResource(
                "Denrei couldn't open the Codex thread (\(why)); send the instruction again to try once more",
                bundle: kit)
        case "codex_exited":
            guard let why = reason() else { return nil }
            return LocalizedStringResource(
                "Denrei lost the Codex thread (\(why)). The next instruction opens it again.", bundle: kit)
        case "codex_turn_refused":
            guard let why = reason() else { return nil }
            return LocalizedStringResource("Codex didn't start the turn (\(why))", bundle: kit)
        case "codex_interrupt_failed":
            guard let why = reason() else { return nil }
            return LocalizedStringResource("Codex didn't stop the turn (\(why)); it goes on", bundle: kit)
        case "codex_unsure_work":
            guard let what = string("what") else { return nil }
            return LocalizedStringResource(
                "Still running, and maybe started at the Mac, so Denrei left it: \(what). End again to end it too.",
                bundle: kit)
        case "codex_work_left":
            guard let why = reason() else { return nil }
            return LocalizedStringResource(
                "Codex stopped the turn, but Denrei couldn't end the command it was waiting for (\(why)). Background Tasks shows what still runs.",
                bundle: kit)
        case "codex_unshown_request":
            guard let method = string("method") else { return nil }
            return LocalizedStringResource(
                "Codex asked for something Denrei can't show (\(method)); answer it at the Mac", bundle: kit)
        case "codex_unshown_declined":
            guard let method = string("method") else { return nil }
            return LocalizedStringResource(
                "Codex asked for something Denrei can't show in full (\(method)), so Denrei declined it", bundle: kit)
        case "codex_left_to_mac":
            guard let method = string("method") else { return nil }
            return LocalizedStringResource(
                "Codex asked for something (\(method)) in a turn that may be the Mac's, so Denrei left it to the Mac; answer it there",
                bundle: kit)
        case "codex_settings_kept":
            guard let why = reason() else { return nil }
            return LocalizedStringResource(
                "Codex couldn't switch to the new settings (\(why)). It runs with the settings it had.", bundle: kit)
        case "claude_not_resumed":
            guard let why = reason(), let hint = string("hint") else { return nil }
            return LocalizedStringResource(
                "Denrei didn't resume Claude Code (\(why)). The next instruction tries again; it can also be continued at the Mac with \(hint).",
                bundle: kit)
        case "claude_resume_stopped":
            guard let why = reason(), let hint = string("hint") else { return nil }
            return LocalizedStringResource(
                "Claude Code couldn't be resumed (\(why)). The session was stopped and rc is off; continue it at the Mac with \(hint).",
                bundle: kit)
        case "wake_failed":
            guard let why = reason() else { return nil }
            return LocalizedStringResource(
                "Codex didn't resume this session (\(why)). Queued instructions stay queued; the next one tries again.",
                bundle: kit)
        case "compacted":
            guard let before = count("before"), let after = count("after") else { return nil }
            return LocalizedStringResource(
                "Compacted the conversation: \(tokens(before)) → \(tokens(after)) tokens.", bundle: kit)
        case "turns_left_out":
            guard let n = count("count") else { return nil }
            return LocalizedStringResource("Earlier turns at the Mac aren't shown here (\(n) left out).", bundle: kit)
        case "copied":
            guard let title = string("title") else { return nil }
            return LocalizedStringResource("This is a copy of “\(title)”. The original stays as it is.", bundle: kit)
        case "continued_in_copy":
            guard let title = string("title") else { return nil }
            return LocalizedStringResource("it goes on in “\(title)”", bundle: kit)
        case "command_failed":
            guard let name = string("name"), let why = reason() else { return nil }
            return LocalizedStringResource("/\(name) failed (\(why)).", bundle: kit)
        case "diff_too_large":
            guard let path = string("path"), let added = count("added"), let removed = count("removed") else { return nil }
            return LocalizedStringResource("\(path): +\(added) -\(removed) (diff too large to show)", bundle: kit)
        case "diff_unread":
            guard let path = string("path") else { return nil }
            return LocalizedStringResource("\(path): changes a file (diff too large to show)", bundle: kit)
        case "diff_unavailable":
            guard let path = string("path") else { return nil }
            return LocalizedStringResource("\(path): (diff not available)", bundle: kit)
        default: return nil
        }
    }

    /// A diff as the Mac sends it, or what stands for one it can't show, in the app's
    /// language, when its `diff_detail` says what that is.
    public static func diff(_ diff: String, detail: JSONValue?) -> String {
        MacText(diff, detail: detail).userText
    }

    /// A token count as Claude Code writes it: `27.7k`, `840`.
    static func tokens(_ n: Int) -> String {
        n < 1000 ? String(n) : String(format: "%.1fk", Double(n) / 1000)
    }

    /// What a launch started (`agent`), in `launch.*` notices.
    private static func started(_ agent: String) -> String? {
        switch agent {
        case "claude": String(localized: "the Claude session", bundle: .module)
        case "codex": String(localized: "the Codex turn", bundle: .module)
        default: nil
        }
    }

    /// Why a session isn't safe to control from a device (`mode`): what follows "The session".
    private static func unsafeMode(_ mode: String) -> String? {
        switch mode {
        case "switched_to_bypass": String(localized: "switched to bypassPermissions", bundle: .module)
        case "switched_to_never_ask": String(localized: "switched to never asking for approval", bundle: .module)
        case "unverifiable": String(localized: "can no longer be verified to run in a sandbox", bundle: .module)
        case "danger_full_access": String(localized: "runs without a sandbox (danger-full-access)", bundle: .module)
        case "profile_disabled": String(localized: "runs with its permission profile disabled", bundle: .module)
        case "unrestricted_files": String(localized: "has unrestricted file-system access", bundle: .module)
        case "writes_anywhere": String(localized: "can write anywhere on the disk", bundle: .module)
        case "unclassified_rule": String(localized: "has a writable file-system rule Denrei can't classify", bundle: .module)
        default: nil
        }
    }

    /// The codes that take no values.
    private static func fixed(_ code: String) -> LocalizedStringResource? {
        switch code {
        // Results that went through.
        case "nothing_running": LocalizedStringResource("nothing is running", bundle: kit)
        case "already_stopping": LocalizedStringResource("already stopping", bundle: kit)
        case "stop_after_approval":
            LocalizedStringResource("an approval is waiting at the PC; the turn stops after it is answered", bundle: kit)
        case "stopping": LocalizedStringResource("stopping", bundle: kit)
        case "rc_off": LocalizedStringResource("rc off", bundle: kit)
        case "allowed_once":
            LocalizedStringResource("no session-wide rule is available for this request; allowed once", bundle: kit)
        case "cancelled": LocalizedStringResource("cancelled", bundle: kit)
        case "ended": LocalizedStringResource("ended", bundle: kit)
        case "already_ended": LocalizedStringResource("already ended", bundle: kit)
        case "starting": LocalizedStringResource("starting", bundle: kit)
        case "discarded": LocalizedStringResource("discarded", bundle: kit)
        case "delivering": LocalizedStringResource("delivering", bundle: kit)
        case "queued_waking":
            LocalizedStringResource("queued; resuming the Codex session to deliver it", bundle: kit)
        case "queued_starting":
            LocalizedStringResource("queued; starting Claude Code to deliver it", bundle: kit)
        case "queued_opening":
            LocalizedStringResource("queued; opening the Codex thread to deliver it", bundle: kit)
        // A conversation the daemon runs, let go or open at the Mac.
        case "busy_releasing":
            LocalizedStringResource(
                "Denrei lets go of this conversation when its turn ends; send it again once the conversation is free",
                bundle: kit)
        case "open_at_mac":
            LocalizedStringResource("the conversation is open at the Mac; close it there, then send again", bundle: kit)
        case "conversation_cleared":
            LocalizedStringResource("the conversation was cleared, and goes on as a new session", bundle: kit)
        case "ran_in_background":
            LocalizedStringResource(
                "it ran as a background session, which Denrei doesn't drive; resume the conversation to go on",
                bundle: kit)
        case "ran_with_exec":
            LocalizedStringResource(
                "it ran with codex exec, which Denrei doesn't drive; resume the conversation to go on", bundle: kit)
        case "started_at_mac":
            LocalizedStringResource(
                "it was started at the Mac, where Denrei doesn't drive it; close it there if it is still open, then resume the conversation to go on",
                bundle: kit)
        case "ended_at_mac": LocalizedStringResource("ended at the Mac with denrei end", bundle: kit)
        case "codex_open_in_app":
            LocalizedStringResource(
                "the conversation is open in another app at the Mac; quit that app there, or continue in a copy", bundle: kit)
        case "codex_archived":
            LocalizedStringResource(
                "the conversation is archived in Codex; unarchive it at the Mac first", bundle: kit)
        case "codex_not_unarchived":
            LocalizedStringResource("Codex couldn't unarchive the conversation; try it at the Mac", bundle: kit)
        case "copy_nothing_yet":
            LocalizedStringResource(
                "the conversation is still in its first turn, so there is nothing to copy yet; try again once that is done",
                bundle: kit)
        case "copied_before_turn":
            LocalizedStringResource(
                "A turn is still running in the original. This copy goes on from before it.", bundle: kit)
        case "codex_no_answer":
            LocalizedStringResource("Codex didn't answer", bundle: kit)
        case "codex_connection_lost":
            LocalizedStringResource("the connection to Codex's app-server was lost", bundle: kit)
        // Ending a Codex session: once what it runs has ended.
        case "codex_still_runs":
            LocalizedStringResource("Codex still runs what the session started", bundle: kit)
        case "session_ending":
            LocalizedStringResource("Denrei is ending this session", bundle: kit)
        case "codex_unsure_turn":
            LocalizedStringResource(
                "A turn runs in this conversation that may have been started at the Mac, so Denrei left it. End again to end it too.",
                bundle: kit)
        // Background tasks.
        case "task_unknown": LocalizedStringResource("the Mac doesn't know this task any more", bundle: kit)
        case "task_over": LocalizedStringResource("it had already ended", bundle: kit)
        case "task_runs_on": LocalizedStringResource("it hasn't stopped yet; try again in a moment", bundle: kit)
        case "task_of_mac": LocalizedStringResource("it was started at the Mac, or may have been", bundle: kit)
        case "task_unread": LocalizedStringResource("its output can't be read now", bundle: kit)
        case "schedule_gone": LocalizedStringResource("it isn't scheduled any more", bundle: kit)
        case "not_queued": LocalizedStringResource("this instruction isn't waiting any more", bundle: kit)
        case "schedule_cancelling": LocalizedStringResource("cancelling it", bundle: kit)
        case "schedule_not_cancelled": LocalizedStringResource("Claude Code didn't cancel what it scheduled", bundle: kit)
        case "schedule_after_turn": LocalizedStringResource("it is cancelled when this turn ends", bundle: kit)
        case "codex_left_at_mac":
            LocalizedStringResource("What was started at the Mac in this conversation goes on there.", bundle: kit)
        case "queued_not_waiting":
            LocalizedStringResource("queued, but the agent is not waiting for remote instructions; it will be delivered when its next turn ends", bundle: kit)
        // What changing a launched session's settings does.
        case "restarting": LocalizedStringResource("restarting", bundle: kit, comment: "A launched session's new settings")
        case "next_turn": LocalizedStringResource("applies from the next turn", bundle: kit)
        case "unchanged": LocalizedStringResource("unchanged", bundle: kit, comment: "A launched session's settings")
        case "closed":
            LocalizedStringResource("closed", bundle: kit, comment: "A session taken off the list (session.close)")
        case "already_closed":
            LocalizedStringResource("already closed", bundle: kit, comment: "A session taken off the list (session.close)")
        // What running a slash command does.
        case "command_running": LocalizedStringResource("running; what it says follows in the session", bundle: kit)
        case "side_asking": LocalizedStringResource("asking beside the conversation", bundle: kit)
        case "compacting": LocalizedStringResource("compacting", bundle: kit, comment: "A launched session's conversation")
        case "queued_restarting":
            LocalizedStringResource("queued; it will be delivered once the session has restarted", bundle: kit)
        case "queued_compacting":
            LocalizedStringResource("queued; it will be delivered once the conversation is compacted", bundle: kit)
        case "queued_at_mac":
            LocalizedStringResource("queued; it will be delivered once the conversation is closed at the Mac", bundle: kit)
        case "queued_for_claude_app":
            LocalizedStringResource("queued; it will be delivered once the Claude app at the Mac is done", bundle: kit)
        case "queued_resuming_claude":
            LocalizedStringResource("queued; resuming the Claude session to deliver it if it is idle", bundle: kit)
        // Why a restart with new settings failed.
        case "bg_copied":
            LocalizedStringResource("claude --bg started a copy of the session instead of resuming it", bundle: kit)
        case "bg_resume_unnamed":
            LocalizedStringResource("claude --bg didn't name the session it resumed", bundle: kit)
        case "restart_timeout":
            LocalizedStringResource("the session didn't come back within 2 minutes", bundle: kit)
        case "session_moved": LocalizedStringResource("the session's directory changed", bundle: kit)
        // Settings refused.
        case "bad_model": LocalizedStringResource("not a model name Denrei accepts", bundle: kit)
        case "bad_effort": LocalizedStringResource("not an effort level this agent takes", bundle: kit)
        case "bad_mode": LocalizedStringResource("not a permission mode Denrei offers", bundle: kit)
        case "codex_no_mode":
            LocalizedStringResource("Codex sessions have no permission mode here", bundle: kit)
        case "unsafe_mode_refused":
            LocalizedStringResource("Denrei doesn't run sessions that bypass permission prompts", bundle: kit)
        case "codex_no_default":
            LocalizedStringResource(
                "Codex can't take a running session back to its default model, effort or permission mode; choose one", bundle: kit)
        case "busy_turn":
            LocalizedStringResource("a turn is running; change the settings when it is idle", bundle: kit)
        case "busy_delivery":
            LocalizedStringResource("an instruction is being delivered; try again in a moment", bundle: kit)
        case "busy_restart":
            LocalizedStringResource("the session is already changing its settings", bundle: kit)
        case "busy_wake":
            LocalizedStringResource("Codex is resuming this session; try again in a moment", bundle: kit)
        case "busy_stop": LocalizedStringResource("the session is being stopped", bundle: kit)
        case "busy_compacting":
            LocalizedStringResource("the session is being compacted; try again when it has finished", bundle: kit)
        case "busy_resuming":
            LocalizedStringResource("the session is being resumed; try again in a moment", bundle: kit)
        case "busy_running":
            LocalizedStringResource("a turn is running; try again when it is idle", bundle: kit)
        case "busy_background":
            LocalizedStringResource("a background task is running; try again when it has finished", bundle: kit)
        // Slash commands refused.
        case "commands_unavailable": LocalizedStringResource("the agent's commands couldn't be read", bundle: kit)
        case "not_an_agent_command":
            LocalizedStringResource("the agent can't run this command from a device", bundle: kit)
        case "command_launched_only":
            LocalizedStringResource("only sessions launched from a device can run this command", bundle: kit)
        case "command_not_offered": LocalizedStringResource("this session doesn't offer this command", bundle: kit)
        case "command_needs_args":
            LocalizedStringResource("say what to ask after the command", bundle: kit)
        case "side_busy":
            LocalizedStringResource("an earlier side question is still being answered", bundle: kit)
        case "side_length":
            LocalizedStringResource("a side question has 1 to 8,000 characters", bundle: kit)
        case "side_not_limited":
            LocalizedStringResource(
                "this Codex can't be kept to reading files in a side chat, so it wasn't asked", bundle: kit)
        case "bad_command_args":
            LocalizedStringResource(
                "a command's arguments are at most 2,000 characters, without control characters", bundle: kit)
        case "settings_not_launched":
            LocalizedStringResource("only sessions launched from a device have settings to change", bundle: kit)
        // Why a launch or a resumption failed.
        case "old_exec_running":
            LocalizedStringResource("the exec from before the restart couldn't be ended", bundle: kit)
        case "bg_failed": LocalizedStringResource("claude --bg failed", bundle: kit)
        case "queue_failed": LocalizedStringResource("codex queue failed", bundle: kit)
        // Refusals.
        case "unknown_session": LocalizedStringResource("unknown session", bundle: kit)
        case "unknown_launch": LocalizedStringResource("unknown launch", bundle: kit)
        case "session_rc_off":
            LocalizedStringResource("this session is not connected (rc is off)", bundle: kit)
        case "unsynced":
            LocalizedStringResource("checking session state, try again in a moment", bundle: kit)
        case "waking":
            LocalizedStringResource("resuming the Codex session; try again in a moment", bundle: kit)
        case "resuming_claude":
            LocalizedStringResource("resuming the Claude session if it is idle; try again in a moment", bundle: kit)
        case "stale": LocalizedStringResource("this command was sent too long ago", bundle: kit)
        case "reconnected_since_sent":
            LocalizedStringResource("the session was reconnected after this command was sent", bundle: kit)
        case "reconnected_since_answered":
            LocalizedStringResource("the session was reconnected after the message you answered", bundle: kit)
        case "newer_turn":
            LocalizedStringResource("a newer turn started at the PC after the message you answered", bundle: kit)
        case "stopped_since_sent":
            LocalizedStringResource("the turn was stopped from this device after this was sent", bundle: kit)
        case "empty_instruction": LocalizedStringResource("the instruction is empty", bundle: kit)
        case "newer_approval": LocalizedStringResource("a newer approval request exists", bundle: kit)
        case "request_closed": LocalizedStringResource("this request is no longer open", bundle: kit)
        case "answer_at_pc":
            LocalizedStringResource("this request can now only be answered at the PC", bundle: kit)
        case "wait_ended":
            LocalizedStringResource("the wait for this request ended; answer it at the PC", bundle: kit)
        case "unsandboxed_now":
            LocalizedStringResource("the session now runs without a sandbox, so rc was turned off; answer it at the PC", bundle: kit)
        case "request_gone":
            LocalizedStringResource("the request is no longer waiting; answer it at the PC", bundle: kit)
        case "not_the_request":
            LocalizedStringResource("this request isn't the one you answered; look at it again", bundle: kit)
        case "file_changed":
            LocalizedStringResource("the file changed since this request was shown; answer it at the PC", bundle: kit)
        case "mode_not_allowed":
            LocalizedStringResource(
                "this session's permission mode isn't allowed on this Mac any more (attach.allow_unsafe_modes is off); choose another in Settings, then send again",
                bundle: kit)
        case "releasing":
            LocalizedStringResource(
                "Denrei is letting go of the conversation; continue it at the Mac once it says it has", bundle: kit)
        case "release_after_turn":
            LocalizedStringResource(
                "Denrei lets go of the conversation when this turn ends; continue it at the Mac once it says it has",
                bundle: kit)
        case "unsafe_start":
            LocalizedStringResource(
                "Claude Code ran in a permission mode Denrei doesn't allow (bypassPermissions), so Denrei ended it",
                bundle: kit)
        case "no_answer": LocalizedStringResource("Claude Code didn't answer", bundle: kit)
        case "file_changed_denied":
            LocalizedStringResource("the file changed since this request was shown, so it was denied", bundle: kit)
        case "wait_ended_denied":
            LocalizedStringResource("the wait for this request ended, so it was denied", bundle: kit)
        case "old_turn":
            LocalizedStringResource("the turn this stop was meant for has ended", bundle: kit)
        case "end_not_launched":
            LocalizedStringResource("only sessions launched from a device can be ended", bundle: kit)
        case "close_rc_on":
            LocalizedStringResource("the session is connected; turn it off first", bundle: kit)
        case "close_launch_active":
            LocalizedStringResource("it runs as launched from a device; end it instead", bundle: kit)
        case "close_busy":
            LocalizedStringResource("the session is being stopped; try again once it has stopped", bundle: kit)
        case "bad_cursor": LocalizedStringResource("not a cursor this command returned", bundle: kit)
        case "not_a_candidate": LocalizedStringResource("not a directory this agent was used in", bundle: kit)
        case "worktree_needs_git": LocalizedStringResource("a worktree needs a Git directory", bundle: kit)
        case "history_slow":
            LocalizedStringResource("reading the agent's history took too long", bundle: kit)
        case "history_unreadable":
            LocalizedStringResource("the agent's conversations couldn't be read", bundle: kit)
        case "resume_bad_id": LocalizedStringResource("not a conversation id", bundle: kit)
        case "resume_not_found": LocalizedStringResource("the agent has no such conversation", bundle: kit)
        case "resume_other_dir":
            LocalizedStringResource("the conversation ran in another directory, or its directory is gone", bundle: kit)
        case "resume_running":
            LocalizedStringResource("the conversation is open elsewhere; close it there first", bundle: kit)
        case "resume_recent":
            LocalizedStringResource(
                "the conversation was written to in the last 2 minutes, so it may be open elsewhere; close it there, or try again later",
                bundle: kit)
        case "resume_no_worktree":
            LocalizedStringResource("a resumed conversation goes on where it ran; leave the worktree off", bundle: kit)
        case "device_uploads_full":
            LocalizedStringResource("too many images are waiting to be sent from this device", bundle: kit)
        case "host_images_full":
            LocalizedStringResource("the Mac keeps too many images; send more once older ones are gone", bundle: kit)
        case "session_images_full":
            LocalizedStringResource("this session keeps too many images; start a new one to send more", bundle: kit)
        case "too_many_images": LocalizedStringResource("at most 6 images go with an instruction", bundle: kit)
        case "image_twice": LocalizedStringResource("an image is named twice", bundle: kit)
        case "image_used": LocalizedStringResource("the image was sent already", bundle: kit)
        case "image_not_usable":
            LocalizedStringResource("an image isn't an upload of this device that it can send here", bundle: kit)
        case "image_too_large": LocalizedStringResource("an image is at most 10 MiB", bundle: kit)
        case "image_type": LocalizedStringResource("only JPEG and PNG images are taken", bundle: kit)
        case "unknown_attachment": LocalizedStringResource("unknown attachment", bundle: kit)
        case "upload_slow": LocalizedStringResource("the upload took too long; try again", bundle: kit)
        case "upload_writing": LocalizedStringResource("the upload is being written; try again", bundle: kit)
        case "images_busy":
            LocalizedStringResource("the Mac is busy with other images; try again", bundle: kit)
        case "db_unwritable":
            LocalizedStringResource("the Denrei daemon can't write its database", bundle: kit)
        case "db_unreadable":
            LocalizedStringResource("the Denrei daemon can't read its database", bundle: kit)
        case "daemon_stopping": LocalizedStringResource("the Denrei daemon is stopping", bundle: kit)
        case "command_unfinished":
            LocalizedStringResource("the Denrei daemon couldn't finish the command", bundle: kit)
        case "attachments_unwritable":
            LocalizedStringResource("the Denrei daemon can't store attachments", bundle: kit)
        case "upload_unwritten":
            LocalizedStringResource("the Denrei daemon couldn't write the upload", bundle: kit)
        case "upload_unread":
            LocalizedStringResource("the Denrei daemon couldn't read the upload", bundle: kit)
        case "result_too_large": LocalizedStringResource("the result is too large to send", bundle: kit)
        // Why an instruction wasn't delivered.
        case "reconnected": LocalizedStringResource("the session was reconnected", bundle: kit)
        case "turn_stopped": LocalizedStringResource("the turn was stopped", bundle: kit)
        case "daemon_restarted": LocalizedStringResource("the Denrei daemon restarted", bundle: kit)
        case "not_continued":
            LocalizedStringResource("Codex ended the turn without going on with it (another hook may have stopped it); send it again if needed", bundle: kit)
        case "sender_revoked": LocalizedStringResource("the device that sent it was revoked", bundle: kit)
        case "may_not_have_arrived":
            LocalizedStringResource("this instruction may not have arrived; resend it if needed", bundle: kit)
        // Why a launch failed, or ended.
        case "bound_elsewhere": LocalizedStringResource("bound to a session it didn't start", bundle: kit)
        case "not_confirmed": LocalizedStringResource("not confirmed in time", bundle: kit)
        case "launch_bypasses":
            LocalizedStringResource("the session bypasses permission prompts (bypassPermissions)", bundle: kit)
        case "launch_never_asks":
            LocalizedStringResource(
                "the session never asks for approval; choose a permission mode to go on", bundle: kit)
        case "launch_sandbox_unverified": LocalizedStringResource("the session's sandbox can't be verified", bundle: kit)
        case "launch_approval_unknown":
            LocalizedStringResource(
                "the session's approval policy isn't one Denrei knows; choose a permission mode to go on", bundle: kit)
        case "launch_writes_outside":
            LocalizedStringResource(
                "the session's sandbox lets it write outside its directory; choose a permission mode to go on", bundle: kit)
        case "launch_profile_outside":
            LocalizedStringResource(
                "your Codex permission profile lets a session write outside its directory, which Denrei doesn't run",
                bundle: kit)
        case "launch_permissions_unkept":
            LocalizedStringResource(
                "the conversation was given permissions at the Mac that Denrei can't keep; choose your usual ones for it there",
                bundle: kit)
        case "compact_settings_changed":
            LocalizedStringResource("the thread's settings changed before /compact", bundle: kit)
        case "compact_settings_unverified":
            LocalizedStringResource("Codex didn't report the thread's settings before /compact", bundle: kit)
        case "codex_thread_never_ran":
            LocalizedStringResource(
                "the Codex thread had no turn yet, and Codex can't open it again; launch a new session", bundle: kit)
        case "directory_moved":
            LocalizedStringResource("the directory changed before the agent started", bundle: kit)
        case "bg_start_unnamed":
            LocalizedStringResource("claude --bg didn't name the session it started", bundle: kit)
        case "exec_ended": LocalizedStringResource("codex exec ended", bundle: kit)
        case "exec_ended_early":
            LocalizedStringResource("codex exec ended before the launch was confirmed", bundle: kit)
        case "session_closed": LocalizedStringResource("its session was closed", bundle: kit)
        // Why a launch's stop failed, or Codex didn't resume a session.
        case "bad_pid": LocalizedStringResource("its process id isn't valid", bundle: kit)
        case "exec_replaced": LocalizedStringResource("its codex exec now runs another program", bundle: kit)
        case "exec_unrecognized": LocalizedStringResource("its codex exec couldn't be recognized", bundle: kit)
        case "no_process_list": LocalizedStringResource("processes couldn't be listed", bundle: kit)
        case "exec_orphans":
            LocalizedStringResource("what its codex exec started still runs without it", bundle: kit)
        case "exec_still_running": LocalizedStringResource("its codex exec didn't end", bundle: kit)
        case "turn_not_run": LocalizedStringResource("its turn didn't run", bundle: kit)
        case "wake_timeout": LocalizedStringResource("it didn't start a turn within 2 minutes", bundle: kit)
        case "wake_withdrawn": LocalizedStringResource("the wake was withdrawn", bundle: kit)
        case "thread_not_uuid": LocalizedStringResource("the thread id isn't a UUID", bundle: kit)
        case "restart_withdrawn": LocalizedStringResource("the restart was withdrawn", bundle: kit)
        case "session_not_uuid": LocalizedStringResource("the session id isn't a UUID", bundle: kit)
        // Why a Claude session wasn't resumed.
        case "claude_turn_running": LocalizedStringResource("a turn is running in it", bundle: kit)
        case "claude_open_at_mac": LocalizedStringResource("it is open in a terminal at the Mac", bundle: kit)
        case "claude_state_unknown":
            LocalizedStringResource("Denrei couldn't tell whether it is idle", bundle: kit)
        case "claude_may_be_asking":
            LocalizedStringResource("it may be waiting at the Mac for a permission or an answer", bundle: kit)
        // Pairing.
        case "pair_gone": LocalizedStringResource("denrei pair is no longer waiting", bundle: kit)
        case "pair_stopped": LocalizedStringResource("denrei pair was stopped", bundle: kit)
        case "pair_replaced": LocalizedStringResource("another pairing started meanwhile", bundle: kit)
        case "revoked_meanwhile": LocalizedStringResource("the device was revoked meanwhile", bundle: kit)
        case "bad_device_name":
            LocalizedStringResource("a device name has 1 to 64 characters and no control characters", bundle: kit)
        // Why an instruction wasn't delivered (cont.).
        case "attachment_gone": LocalizedStringResource("an image of it is no longer kept", bundle: kit)
        case "upload_mismatch": LocalizedStringResource("the upload doesn't match its sha256; send it again", bundle: kit)
        case "not_an_image":
            LocalizedStringResource(
                "not a JPEG or PNG image of the declared type, at most 8192 pixels a side and 256 MiB decoded", bundle: kit)
        // Why rc went off.
        case "turned_off_at_pc": LocalizedStringResource("turned off at the Mac", bundle: kit)
        case "turned_off_from_device": LocalizedStringResource("turned off from a device", bundle: kit)
        case "turned_off_daemon_off": LocalizedStringResource("turned off with denrei off", bundle: kit)
        case "launch_unconfirmed": LocalizedStringResource("the launch couldn't be confirmed", bundle: kit)
        case "session_ended": LocalizedStringResource("the session ended", bundle: kit)
        case "unsafe_mode": LocalizedStringResource("unsafe permission mode", bundle: kit)
        case "not_launch_session": LocalizedStringResource("not the session the launch started", bundle: kit)
        case "restart_failed": LocalizedStringResource("the restart with new settings failed", bundle: kit)
        case "resume_failed": LocalizedStringResource("the session couldn't be resumed", bundle: kit)
        case "it_failed": LocalizedStringResource("it failed", bundle: kit)
        case "claude_background_running":
            LocalizedStringResource("a background task it started is still running", bundle: kit)
        case "claude_stopped_elsewhere": LocalizedStringResource("it was stopped outside Denrei", bundle: kit)
        case "command_slow": LocalizedStringResource("it didn't finish in time", bundle: kit)
        case "nothing_said": LocalizedStringResource("it said nothing", bundle: kit)
        // Pairing (cont.).
        case "not_confirmed_at_mac": LocalizedStringResource("not confirmed at the Mac", bundle: kit)
        case "cancelled_on_device": LocalizedStringResource("cancelled on the device", bundle: kit)
        case "pairing_timed_out": LocalizedStringResource("the pairing timed out", bundle: kit)
        case "bad_confirmation":
            LocalizedStringResource("the device sent something other than its confirmation", bundle: kit)
        // Versions.
        case "app_too_old": LocalizedStringResource("Denrei on this device is too old for this Mac; update it", bundle: kit)
        case "mac_too_old":
            LocalizedStringResource(
                "Denrei for Mac on this Mac is too old for Denrei on this device; update Denrei for Mac", bundle: kit)
        case "unknown_command":
            LocalizedStringResource("Denrei for Mac on this Mac doesn't know this command; update Denrei for Mac", bundle: kit)
        // Notices.
        case "stopped": LocalizedStringResource("Stopped.", bundle: kit)
        case "event_withheld":
            LocalizedStringResource("An event was withheld because masking changed its structure.", bundle: kit)
        case "claude_settings_changed": LocalizedStringResource("Claude Code restarted with the new settings.", bundle: kit)
        case "claude_settings_taken": LocalizedStringResource("Claude Code runs with the new settings.", bundle: kit)
        case "claude_settings_later":
            LocalizedStringResource("The new settings apply once the conversation goes on here.", bundle: kit)
        case "schedule_waits":
            LocalizedStringResource(
                "Denrei on the Mac restarted. What is scheduled in this conversation runs again once you send something.",
                bundle: kit)
        case "opened_at_mac_waits":
            LocalizedStringResource(
                "The conversation was opened at the Mac during a turn. To go on there, open it again once the turn has ended.",
                bundle: kit)
        // Going on with a conversation a terminal at the Mac has open.
        case "taking_over":
            LocalizedStringResource("closing the session at the Mac to continue here", bundle: kit)
        case "take_over_when_idle":
            LocalizedStringResource("it continues here once the Mac is done", bundle: kit)
        case "take_over_too_late":
            LocalizedStringResource("it is being closed at the Mac already, to continue here", bundle: kit)
        case "taken_over":
            LocalizedStringResource("nothing at the Mac has this conversation open any more", bundle: kit)
        case "mac_working": LocalizedStringResource("the session at the Mac is working", bundle: kit)
        case "mac_changed":
            LocalizedStringResource("another session at the Mac has this conversation open now", bundle: kit)
        case "mac_not_closable":
            LocalizedStringResource("Denrei can't close this session at the Mac; close it there", bundle: kit)
        case "mac_suspended":
            LocalizedStringResource(
                "the session at the Mac is suspended (Ctrl-Z); bring it back with fg and close it there", bundle: kit)
        case "mac_not_ended":
            LocalizedStringResource("the session at the Mac didn't close; close it there", bundle: kit)
        case "mac_reopened": LocalizedStringResource("It was opened at the Mac again.", bundle: kit)
        case "claude_app_answers":
            LocalizedStringResource(
                "The Claude app at the Mac works in this conversation too. What you send waits until it is done.",
                bundle: kit)
        case "answered_twice":
            LocalizedStringResource(
                "This conversation was answered here and at the Mac at the same time. Claude goes on from the answer that came last, and doesn't remember the other one.",
                bundle: kit)
        // Sent by daemons that refused instructions while a conversation was open at the Mac.
        case "opened_at_mac":
            LocalizedStringResource(
                "The conversation was opened at the Mac. Denrei lets go of it when this turn ends, and refuses instructions from devices until it is closed there.",
                bundle: kit)
        case "turn_interrupted":
            LocalizedStringResource("The turn was interrupted: the Denrei daemon restarted.", bundle: kit)
        case "codex_settings_changed": LocalizedStringResource("The new settings apply from Codex's next turn.", bundle: kit)
        case "compacted_plain": LocalizedStringResource("Compacted the conversation.", bundle: kit)
        case "earlier_turns_left_out": LocalizedStringResource("Earlier turns at the Mac aren't shown here.", bundle: kit)
        default: nil
        }
    }
}
