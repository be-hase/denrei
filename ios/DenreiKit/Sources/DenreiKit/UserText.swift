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
        case .pairingRefused(let why): String(localized: "Not paired: \(Self.reason(why))", bundle: .module)
        case .pairingCancelled: String(localized: "Cancelled on the Mac.", bundle: .module)
        case .unpaired: String(localized: "This Mac removed this device.", bundle: .module)
        case .closed: String(localized: "The connection was closed.", bundle: .module)
        case .noAnswer: String(localized: "The Mac didn't answer over the internet.", bundle: .module)
        case .noDirectPath: String(localized: "This network can't connect directly to the Mac.", bundle: .module)
        case .gateway(let error): error.errorDescription
        }
    }

    /// The reason in an error, in the app's language when it is one of this package's own.
    /// Any other (the system's, already in the device's language, or the Mac's) is given as
    /// it is.
    public static func reason(_ why: String) -> String {
        switch why {
        case LocalBrowser.deniedMessage:
            String(localized: "local network access is off for denrei", bundle: .module)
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
        case Reason.noPushAddress, SealedPush.Failure.noEnrollment.description:
            String(localized: "connect to the Mac on the local network once first", bundle: .module)
        case Reason.unstored: String(localized: "this device couldn't store the Mac's details", bundle: .module)
        // The Mac's own, as denrei on the Mac words them; any other is shown as it came.
        case "this device is not paired": String(localized: "this device is not paired", bundle: .module)
        // Its words as the daemon sends them; the screen says where to start pairing.
        case "no pairing is waiting; run denrei pair":
            String(localized: "no pairing is waiting", bundle: .module)
        case "another device is pairing": String(localized: "another device is pairing", bundle: .module)
        case "not confirmed at the Mac": String(localized: "not confirmed at the Mac", bundle: .module)
        case Reason.expired: String(localized: "the pairing timed out", bundle: .module)
        default: MacText.localized(why) ?? why
        }
    }

    /// The reason of a handshake or resumption abort, in the app's language, if it is one
    /// that denrei on the Mac gives (or this package, for a revoked device); `nil` for any
    /// other. An abort is cleartext and unauthenticated, so anyone on the network could have
    /// sent it: its text is never shown as it came.
    public static func refusalReason(_ why: String) -> String? {
        switch why {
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
        static let noPushAddress = "the Mac hasn't given this device a push address yet"
        public static let unstored = "this device couldn't store the Mac's details"
    }
}

extension GatewayError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .badURL: String(localized: "The push gateway's URL isn't valid.", bundle: .module)
        case .unregistered: String(localized: "The push address is no longer valid.", bundle: .module)
        case .rateLimited(let after):
            String(localized: "The push gateway asks to wait \(Self.wait(after)) before trying again.", bundle: .module)
        case .tooLarge: String(localized: "Too large for a push.", bundle: .module)
        case .refused(let status, let message):
            message.isEmpty
                ? String(localized: "The push gateway refused (\(status)).", bundle: .module)
                : String(localized: "The push gateway refused (\(status): \(message)).", bundle: .module)
        case .network: String(localized: "The push gateway can't be reached.", bundle: .module)
        case .malformed: String(localized: "The push gateway's answer couldn't be read.", bundle: .module)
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
        case .notAPairingLink: String(localized: "This is not a denrei pairing link.", bundle: .module)
        case .unsupportedVersion:
            String(localized: "This pairing link is for a newer version of denrei. Update the app.", bundle: .module)
        case .missing, .invalid, .hostMismatch:
            String(localized: "This pairing link is damaged. Copy it again, or scan the QR code.", bundle: .module)
        }
    }
}

extension AttachmentTransfer.Failure: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case let .refused(code, message):
            String(localized: "The Mac refused the image: \(message.map(MacText.userText) ?? code)", bundle: .module)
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

/// The text of an alert. The Mac composes it in English; what this version knows is shown in
/// the app's language, from the alert's verified fields. Anything else is shown as it came,
/// like what the agent wrote.
enum AlertText {
    static func shown(_ alert: AlertContent) -> (title: String, body: String) {
        (title(alert) ?? alert.title, body(alert) ?? alert.body)
    }

    /// `localized`, if the Mac's `text` is the English it stands for. Text as long as `max`
    /// may have been cut, and says less than it meant: it is shown as it came, like any whose
    /// translation wouldn't fit.
    private static func matching(_ text: String, _ english: String, _ max: Int, _ localized: @autoclosure () -> String) -> String? {
        guard text.count < max, text == english else { return nil }
        let localized = localized()
        return localized.count <= max ? localized : nil
    }

    private static func title(_ alert: AlertContent) -> String? {
        let agent: String
        switch alert.agent {
        case .claude: agent = "Claude"
        case .codex: agent = "Codex"
        default: return nil
        }
        // Its directory, or its label.
        let name = [alert.dir, alert.label].compactMap { $0 }.first { !$0.isEmpty }
        let english = "\(agent) · \(name ?? "a session")"
        let who = "\(agent) · \(name ?? String(localized: "a session", bundle: .module))"
        func pick(_ suffix: String, _ localized: @autoclosure () -> String) -> String? {
            matching(alert.title, english + suffix, AlertContent.maxTitle, localized())
        }
        switch alert.kind {
        case .approval: return pick(" needs approval", String(localized: "\(who) needs approval", bundle: .module))
        case .turn: return pick(" finished", String(localized: "\(who) finished", bundle: .module))
        case .question:
            return pick(" asks", String(localized: "\(who) asks", bundle: .module))
                ?? pick(" is waiting for you", String(localized: "\(who) is waiting for you", bundle: .module))
        case .connection:
            return pick(" connected", String(localized: "\(who) connected", bundle: .module))
                ?? pick(" disconnected", String(localized: "\(who) disconnected", bundle: .module))
        case .problem:
            return pick(
                ": a message may not have arrived",
                String(localized: "\(who): a message may not have arrived", bundle: .module)) ?? pick("", who)
        case .approvalResolved: return pick("", who)
        }
    }

    private static func body(_ alert: AlertContent) -> String? {
        // The Mac makes a body one line: each run of whitespace (in a device's name, say) a space.
        func pick(_ english: String, _ localized: @autoclosure () -> String) -> String? {
            matching(alert.body, english.split(whereSeparator: \.isWhitespace).joined(separator: " "), AlertContent.maxBody, localized())
        }
        switch (alert.kind, alert.event?.body) {
        case let (.approvalResolved, .approvalResolved(_, decision, by)?):
            switch decision {
            case .allow, .allowSession:
                return by.flatMap { pick("Allowed from \($0)", String(localized: "Allowed from \($0)", bundle: .module)) }
                    ?? pick("Allowed", String(localized: "Allowed", bundle: .module))
            case .deny:
                return by.flatMap { pick("Denied from \($0)", String(localized: "Denied from \($0)", bundle: .module)) }
                    ?? pick("Denied", String(localized: "Denied", bundle: .module))
            case .pc: return pick("Answered at the Mac", String(localized: "Answered at the Mac", bundle: .module))
            case .handedBack: return pick("Answer it at the Mac", String(localized: "Answer it at the Mac", bundle: .module))
            case .expired: return pick("No longer waiting", String(localized: "No longer waiting", bundle: .module))
            default: return nil
            }
        case (.connection, .sessionConnected?) where (alert.label ?? "").isEmpty:
            return pick("Remote control is on", String(localized: "Remote control is on", bundle: .module))
        case (.connection, .sessionDisconnected(_, let reason)?):
            return pick(reason, DisconnectReason.userText(reason))
        case let (.problem, .promptState(_, _, reason?, _)?):
            return MacText.localized(reason).flatMap { pick(reason, $0) }
        case (.problem, .promptState?):
            return pick("Check the session at the Mac", String(localized: "Check the session at the Mac", bundle: .module))
        case let (.problem, .notice(_, code, text, _)?):
            let shown = MacText.notice(code: code, text: text)
            return shown == text ? nil : pick(text, shown)
        default: return nil
        }
    }
}

/// Why a session's remote control went off (`session.disconnected`'s `reason`).
public enum DisconnectReason {
    /// In the app's language, when it is one this version knows.
    public static func userText(_ reason: String) -> String {
        known(reason) ?? reason
    }

    static func known(_ reason: String) -> String? {
        switch reason {
        case "turned off at the PC": return String(localized: "turned off at the Mac", bundle: .module)
        case "turned off from a device": return String(localized: "turned off from a device", bundle: .module)
        case "turned off with denrei off": return String(localized: "turned off with denrei off", bundle: .module)
        case "the launch couldn't be confirmed": return String(localized: "the launch couldn't be confirmed", bundle: .module)
        case "the session ended": return String(localized: "the session ended", bundle: .module)
        case "unsafe permission mode": return String(localized: "unsafe permission mode", bundle: .module)
        case "not the session the launch started":
            return String(localized: "not the session the launch started", bundle: .module)
        case "the restart with new settings failed":
            return String(localized: "the restart with new settings failed", bundle: .module)
        default: break
        }
        // The device's name, as the Mac has it.
        if let device = MacText.inside(reason, "the launch was ended from ", "") {
            return String(localized: "the launch was ended from \(device)", bundle: .module)
        }
        if let device = MacText.inside(reason, "ended from ", "") {
            return String(localized: "ended from \(device)", bundle: .module)
        }
        return nil
    }
}

/// What denrei on the Mac writes for the user in English where no code says it: a result's
/// `message`, a reason (`prompt.state`, `launch.updated`), a notice's `text`. What this
/// version knows is shown in the app's language, from the exact English; anything else as it
/// came, like what an agent or a tool wrote.
public enum MacText {
    /// `text` in the app's language when this version knows it, otherwise as it came.
    public static func userText(_ text: String) -> String {
        localized(text) ?? text
    }

    /// `text` in the app's language, if this version knows it.
    public static func localized(_ text: String) -> String? {
        if let known = fixed(text) ?? DisconnectReason.known(text) { return known }
        if let reason = inside(text, "rc was turned off (", ")") {
            return String(localized: "rc was turned off (\(DisconnectReason.userText(reason)))", bundle: .module)
        }
        if let n = inside(text, "queued; will be delivered when the current turn ends (", " in queue)").flatMap({ Int($0) }) {
            return String(localized: "queued; will be delivered when the current turn ends (\(n) in queue)", bundle: .module)
        }
        if let n = inside(text, "", " instructions are already waiting").flatMap({ Int($0) }) {
            return String(localized: "\(n) instructions are already waiting", bundle: .module)
        }
        if let n = inside(text, "", " instructions are already waiting; resuming the Codex session to deliver them")
            .flatMap({ Int($0) }) {
            return String(localized: "\(n) instructions are already waiting; resuming the Codex session to deliver them", bundle: .module)
        }
        if let n = inside(text, "", " launched sessions are already running; end one first").flatMap({ Int($0) }) {
            return String(localized: "\(n) launched sessions are already running; end one first", bundle: .module)
        }
        if let agent = inside(text, "the ", " command wasn't found"), ["claude", "codex"].contains(agent) {
            return String(localized: "the \(agent) command wasn't found", bundle: .module)
        }
        if let why = inside(text, "the session ", "").flatMap(sessionMode) {
            return String(localized: "the session \(why)", bundle: .module, comment: "Why a launch failed")
        }
        if let name = inside(text, "a device named \"", "\" is already paired").flatMap(unquoted) {
            return String(localized: "a device named \"\(name)\" is already paired", bundle: .module)
        }
        if let why = inside(text, "claude stop: ", "") {
            return String(localized: "claude stop: \(userText(why))", bundle: .module)
        }
        if let why = inside(text, "Codex's local app-server didn't start: ", "") {
            let why = why == "it failed" ? String(localized: "it failed", bundle: .module) : why
            return String(localized: "Codex's local app-server didn't start: \(why)", bundle: .module)
        }
        return nil
    }

    /// A notice's text, by its code: in the app's language when this version knows it. The
    /// text of an `agent.*` notice is the agent's own, shown as it came.
    public static func notice(code: String, text: String) -> String {
        switch code {
        case "turn.stopped" where text == "Stopped.":
            return String(localized: "Stopped.", bundle: .module)
        case "event.withheld" where text == "An event was withheld because masking changed its structure.":
            return String(localized: "An event was withheld because masking changed its structure.", bundle: .module)
        case "session.unsafe_mode":
            guard let what = inside(text, "The session ", ", so rc was turned off.").flatMap(sessionMode) else { break }
            return String(localized: "The session \(what), so rc was turned off.", bundle: .module)
        case "approval.at_pc":
            guard let rest = inside(text, "Approval needed at the PC (", "") else { break }
            for (english, why) in [
                ("too many requests waiting on devices", String(localized: "too many requests waiting on devices", bundle: .module)),
                ("too large to show on a device", String(localized: "too large to show on a device", bundle: .module)),
            ] where rest.hasPrefix(english + "): ") {
                let summary = String(rest.dropFirst(english.count + 3))
                return String(localized: "Approval needed at the Mac (\(why)): \(summary)", bundle: .module)
            }
        case "launch.stopped":
            guard let what = inside(text, "denrei stopped ", " this launch started.").flatMap(started) else { break }
            return String(localized: "denrei stopped \(what) this launch started.", bundle: .module)
        case "launch.stop_failed":
            let tail = "). End tries again; it can also be ended at the PC."
            guard let rest = inside(text, "denrei couldn't stop ", tail) else { break }
            for english in ["the Claude session", "the codex exec"] where rest.hasPrefix(english + " this launch started (") {
                let reason = String(rest.dropFirst(english.count + " this launch started (".count))
                guard let what = started(english) else { break }
                return String(
                    localized: "denrei couldn't stop \(what) this launch started (\(userText(reason))). End tries again; it can also be ended at the Mac.",
                    bundle: .module)
            }
        case "launch.settings_changed":
            switch text {
            case "Claude Code restarted with the new settings.":
                return String(localized: "Claude Code restarted with the new settings.", bundle: .module)
            case "The new settings apply from Codex's next turn.":
                return String(localized: "The new settings apply from Codex's next turn.", bundle: .module)
            default: break
            }
        case "launch.settings_failed":
            if let why = inside(text, "Claude Code couldn't restart with the new settings (", "). It keeps running with its previous settings.") {
                return String(
                    localized: "Claude Code couldn't restart with the new settings (\(userText(why))). It keeps running with its previous settings.",
                    bundle: .module)
            }
            let stoppedTail = "The session was stopped and rc is off; continue it at the Mac with "
            if let rest = inside(text, "Claude Code couldn't restart with the new settings (", "."),
               let cut = rest.range(of: "). " + stoppedTail, options: .backwards) {
                let why = String(rest[..<cut.lowerBound])
                let hint = String(rest[cut.upperBound...])
                return String(
                    localized: "Claude Code couldn't restart with the new settings (\(userText(why))). The session was stopped and rc is off; continue it at the Mac with \(hint).",
                    bundle: .module)
            }
            if let why = inside(text, "Codex couldn't switch to the new settings (", "). It runs with the settings it had.") {
                return String(
                    localized: "Codex couldn't switch to the new settings (\(userText(why))). It runs with the settings it had.",
                    bundle: .module)
            }
        case "launch.wake_failed":
            let tail = "). Queued instructions stay queued; the next one tries again."
            guard let why = inside(text, "Codex didn't resume this session (", tail) else { break }
            return String(
                localized: "Codex didn't resume this session (\(userText(why))). Queued instructions stay queued; the next one tries again.",
                bundle: .module)
        default:
            break
        }
        return text
    }

    /// The text between `prefix` and `suffix`, if `text` is made of them and something between.
    static func inside(_ text: String, _ prefix: String, _ suffix: String) -> String? {
        guard text.hasPrefix(prefix), text.hasSuffix(suffix), text.count > prefix.count + suffix.count else { return nil }
        return String(text.dropFirst(prefix.count).dropLast(suffix.count))
    }

    /// A name as the Mac quotes it (Rust's `{:?}`, without its quotes): its escapes undone.
    /// `nil` for one this doesn't read, which is then shown as it came.
    static func unquoted(_ quoted: String) -> String? {
        var out = ""
        var chars = quoted.makeIterator()
        while let c = chars.next() {
            guard c == "\\" else {
                out.append(c)
                continue
            }
            switch chars.next() {
            case "\\": out.append("\\")
            case "\"": out.append("\"")
            case "'": out.append("'")
            case "n": out.append("\n")
            case "t": out.append("\t")
            case "r": out.append("\r")
            case "0": out.append("\0")
            case "u":
                guard chars.next() == "{" else { return nil }
                var hex = ""
                while let h = chars.next(), h != "}" { hex.append(h) }
                guard let v = UInt32(hex, radix: 16), let scalar = Unicode.Scalar(v) else { return nil }
                out.unicodeScalars.append(scalar)
            default: return nil
            }
        }
        return out
    }

    /// A diff as the Mac sends it, with what stands for one it can't show (too large, or not
    /// available) in the app's language. Such a line is the file's path and the Mac's words,
    /// so it never starts like a line of a diff.
    public static func diff(_ diff: String) -> String {
        guard diff.contains(tooLarge) || diff.contains(unavailable) else { return diff }
        return diff.components(separatedBy: "\n").map { line in
            guard let first = line.first, !" +-@\\".contains(first) else { return line }
            return diffSummary(line) ?? line
        }.joined(separator: "\n")
    }

    private static let tooLarge = "(diff too large to show)"
    private static let unavailable = "(diff not available)"

    private static func diffSummary(_ line: String) -> String? {
        if let path = inside(line, "", ": changes a file " + tooLarge) {
            return String(localized: "\(path): changes a file (diff too large to show)", bundle: .module)
        }
        if let path = inside(line, "", ": " + unavailable) {
            return String(localized: "\(path): (diff not available)", bundle: .module)
        }
        // "{path}: +{added} -{removed} (diff too large to show)"
        guard let rest = inside(line, "", " " + tooLarge), let colon = rest.range(of: ": +", options: .backwards) else { return nil }
        let counts = rest[colon.upperBound...].split(separator: " ")
        guard counts.count == 2, let added = Int(counts[0]), counts[1].hasPrefix("-"), let removed = Int(counts[1].dropFirst())
        else { return nil }
        let path = String(rest[..<colon.lowerBound])
        return String(localized: "\(path): +\(added) -\(removed) (diff too large to show)", bundle: .module)
    }

    /// What a launch started, in `launch.*` notices.
    private static func started(_ what: String) -> String? {
        switch what {
        case "the Claude session": String(localized: "the Claude session", bundle: .module)
        case "the codex exec": String(localized: "the codex exec", bundle: .module)
        default: nil
        }
    }

    /// Why a session isn't safe to control from a device: what follows "The session".
    private static func sessionMode(_ what: String) -> String? {
        switch what {
        case "switched to bypassPermissions": String(localized: "switched to bypassPermissions", bundle: .module)
        case "switched to never asking for approval":
            String(localized: "switched to never asking for approval", bundle: .module)
        case "can no longer be verified to run in a sandbox":
            String(localized: "can no longer be verified to run in a sandbox", bundle: .module)
        case "runs without a sandbox (danger-full-access)":
            String(localized: "runs without a sandbox (danger-full-access)", bundle: .module)
        case "runs with its permission profile disabled":
            String(localized: "runs with its permission profile disabled", bundle: .module)
        case "has unrestricted file-system access": String(localized: "has unrestricted file-system access", bundle: .module)
        case "can write anywhere on the disk": String(localized: "can write anywhere on the disk", bundle: .module)
        case "has a writable file-system rule denrei can't classify":
            String(localized: "has a writable file-system rule denrei can't classify", bundle: .module)
        default: nil
        }
    }

    // The Mac's words as it writes them; the English shown is the same.
    private static func fixed(_ text: String) -> String? {
        switch text {
        // Results that went through.
        case "nothing is running": String(localized: "nothing is running", bundle: .module)
        case "already stopping": String(localized: "already stopping", bundle: .module)
        case "an approval is waiting at the PC; the turn stops after it is answered":
            String(localized: "an approval is waiting at the PC; the turn stops after it is answered", bundle: .module)
        case "stopping": String(localized: "stopping", bundle: .module)
        case "rc off": String(localized: "rc off", bundle: .module)
        case "no session-wide rule is available for this request; allowed once":
            String(localized: "no session-wide rule is available for this request; allowed once", bundle: .module)
        case "cancelled": String(localized: "cancelled", bundle: .module)
        case "ended": String(localized: "ended", bundle: .module)
        case "already ended": String(localized: "already ended", bundle: .module)
        case "starting": String(localized: "starting", bundle: .module)
        case "discarded": String(localized: "discarded", bundle: .module)
        case "delivering": String(localized: "delivering", bundle: .module)
        case "queued; resuming the Codex session to deliver it":
            String(localized: "queued; resuming the Codex session to deliver it", bundle: .module)
        case "queued, but the agent is not waiting for remote instructions; it will be delivered when its next turn ends":
            String(localized: "queued, but the agent is not waiting for remote instructions; it will be delivered when its next turn ends", bundle: .module)
        // What changing a launched session's settings does.
        case "restarting": String(localized: "restarting", bundle: .module, comment: "A launched session's new settings")
        case "applies from the next turn": String(localized: "applies from the next turn", bundle: .module)
        case "unchanged": String(localized: "unchanged", bundle: .module, comment: "A launched session's settings")
        case "queued; it will be delivered once the session has restarted":
            String(localized: "queued; it will be delivered once the session has restarted", bundle: .module)
        // Why a restart with new settings failed.
        case "claude --bg started a copy of the session instead of resuming it":
            String(localized: "claude --bg started a copy of the session instead of resuming it", bundle: .module)
        case "claude --bg didn't name the session it resumed":
            String(localized: "claude --bg didn't name the session it resumed", bundle: .module)
        case "the session didn't come back within 2 minutes":
            String(localized: "the session didn't come back within 2 minutes", bundle: .module)
        case "the session's directory changed": String(localized: "the session's directory changed", bundle: .module)
        // Settings refused.
        case "not a model name denrei accepts": String(localized: "not a model name denrei accepts", bundle: .module)
        case "not an effort level this agent takes": String(localized: "not an effort level this agent takes", bundle: .module)
        case "not a permission mode denrei offers": String(localized: "not a permission mode denrei offers", bundle: .module)
        case "Codex sessions have no permission mode here":
            String(localized: "Codex sessions have no permission mode here", bundle: .module)
        case "denrei doesn't run sessions that bypass permission prompts":
            String(localized: "denrei doesn't run sessions that bypass permission prompts", bundle: .module)
        case "Codex can't take a running session back to its default model or effort; choose one":
            String(localized: "Codex can't take a running session back to its default model or effort; choose one", bundle: .module)
        case "a turn is running; change the settings when it is idle":
            String(localized: "a turn is running; change the settings when it is idle", bundle: .module)
        case "an instruction is being delivered; try again in a moment":
            String(localized: "an instruction is being delivered; try again in a moment", bundle: .module)
        case "the session is already changing its settings":
            String(localized: "the session is already changing its settings", bundle: .module)
        case "Codex is resuming this session; try again in a moment":
            String(localized: "Codex is resuming this session; try again in a moment", bundle: .module)
        case "the session is being stopped": String(localized: "the session is being stopped", bundle: .module)
        case "only sessions launched from a device have settings to change":
            String(localized: "only sessions launched from a device have settings to change", bundle: .module)
        // Why a launch or a resumption failed.
        case "the exec from before the restart couldn't be ended":
            String(localized: "the exec from before the restart couldn't be ended", bundle: .module)
        case "claude --bg failed": String(localized: "claude --bg failed", bundle: .module)
        case "codex queue failed": String(localized: "codex queue failed", bundle: .module)
        // Refusals.
        case "unknown session": String(localized: "unknown session", bundle: .module)
        case "unknown launch": String(localized: "unknown launch", bundle: .module)
        case "this session is not connected (rc is off)":
            String(localized: "this session is not connected (rc is off)", bundle: .module)
        case "checking session state, try again in a moment":
            String(localized: "checking session state, try again in a moment", bundle: .module)
        case "resuming the Codex session; try again in a moment":
            String(localized: "resuming the Codex session; try again in a moment", bundle: .module)
        case "this command was sent too long ago": String(localized: "this command was sent too long ago", bundle: .module)
        case "the session was reconnected after this command was sent":
            String(localized: "the session was reconnected after this command was sent", bundle: .module)
        case "the session was reconnected after the message you answered":
            String(localized: "the session was reconnected after the message you answered", bundle: .module)
        case "a newer turn started at the PC after the message you answered":
            String(localized: "a newer turn started at the PC after the message you answered", bundle: .module)
        case "the turn was stopped from this device after this was sent":
            String(localized: "the turn was stopped from this device after this was sent", bundle: .module)
        case "the instruction is empty": String(localized: "the instruction is empty", bundle: .module)
        case "a newer approval request exists": String(localized: "a newer approval request exists", bundle: .module)
        case "this request is no longer open": String(localized: "this request is no longer open", bundle: .module)
        case "this request can now only be answered at the PC":
            String(localized: "this request can now only be answered at the PC", bundle: .module)
        case "the wait for this request ended; answer it at the PC":
            String(localized: "the wait for this request ended; answer it at the PC", bundle: .module)
        case "the session now runs without a sandbox, so rc was turned off; answer it at the PC":
            String(localized: "the session now runs without a sandbox, so rc was turned off; answer it at the PC", bundle: .module)
        case "the request is no longer waiting; answer it at the PC":
            String(localized: "the request is no longer waiting; answer it at the PC", bundle: .module)
        case "this request isn't the one you answered; look at it again":
            String(localized: "this request isn't the one you answered; look at it again", bundle: .module)
        case "the file changed since this request was shown; answer it at the PC":
            String(localized: "the file changed since this request was shown; answer it at the PC", bundle: .module)
        case "the turn this stop was meant for has ended":
            String(localized: "the turn this stop was meant for has ended", bundle: .module)
        case "only sessions launched from a device can be ended":
            String(localized: "only sessions launched from a device can be ended", bundle: .module)
        case "not a cursor this command returned": String(localized: "not a cursor this command returned", bundle: .module)
        case "not a directory this agent was used in": String(localized: "not a directory this agent was used in", bundle: .module)
        case "a worktree needs a Git directory": String(localized: "a worktree needs a Git directory", bundle: .module)
        case "reading the agent's history took too long":
            String(localized: "reading the agent's history took too long", bundle: .module)
        case "too many images are waiting to be sent from this device":
            String(localized: "too many images are waiting to be sent from this device", bundle: .module)
        case "the Mac keeps too many images; send more once older ones are gone":
            String(localized: "the Mac keeps too many images; send more once older ones are gone", bundle: .module)
        case "this session keeps too many images; start a new one to send more":
            String(localized: "this session keeps too many images; start a new one to send more", bundle: .module)
        case "this device has too many Live Activities on this Mac":
            String(localized: "this device has too many Live Activities on this Mac", bundle: .module)
        case "at most 6 images go with an instruction": String(localized: "at most 6 images go with an instruction", bundle: .module)
        case "an image is named twice": String(localized: "an image is named twice", bundle: .module)
        case "the image was sent already": String(localized: "the image was sent already", bundle: .module)
        case "an image isn't an upload of this device that it can send here":
            String(localized: "an image isn't an upload of this device that it can send here", bundle: .module)
        case "an image is at most 10 MiB": String(localized: "an image is at most 10 MiB", bundle: .module)
        case "only JPEG and PNG images are taken": String(localized: "only JPEG and PNG images are taken", bundle: .module)
        case "unknown attachment": String(localized: "unknown attachment", bundle: .module)
        case "the upload took too long; try again": String(localized: "the upload took too long; try again", bundle: .module)
        case "the upload is being written; try again": String(localized: "the upload is being written; try again", bundle: .module)
        case "the Mac is busy with other images; try again":
            String(localized: "the Mac is busy with other images; try again", bundle: .module)
        case "the denrei daemon can't write its database":
            String(localized: "the denrei daemon can't write its database", bundle: .module)
        case "the denrei daemon can't read its database":
            String(localized: "the denrei daemon can't read its database", bundle: .module)
        case "the denrei daemon is stopping": String(localized: "the denrei daemon is stopping", bundle: .module)
        case "the denrei daemon couldn't finish the command":
            String(localized: "the denrei daemon couldn't finish the command", bundle: .module)
        case "the denrei daemon can't store attachments":
            String(localized: "the denrei daemon can't store attachments", bundle: .module)
        case "the denrei daemon couldn't write the upload":
            String(localized: "the denrei daemon couldn't write the upload", bundle: .module)
        case "the denrei daemon couldn't read the upload":
            String(localized: "the denrei daemon couldn't read the upload", bundle: .module)
        case "the result is too large to send": String(localized: "the result is too large to send", bundle: .module)
        case "this Live Activity's reference isn't known (any more)":
            String(localized: "this Live Activity's reference isn't known (any more)", bundle: .module)
        case "this Live Activity has ended": String(localized: "this Live Activity has ended", bundle: .module)
        // Why an instruction wasn't delivered.
        case "the session was reconnected": String(localized: "the session was reconnected", bundle: .module)
        case "the turn was stopped": String(localized: "the turn was stopped", bundle: .module)
        case "the denrei daemon restarted": String(localized: "the denrei daemon restarted", bundle: .module)
        case "Codex ended the turn without going on with it (another hook may have stopped it); send it again if needed":
            String(localized: "Codex ended the turn without going on with it (another hook may have stopped it); send it again if needed", bundle: .module)
        case "the device that sent it was revoked": String(localized: "the device that sent it was revoked", bundle: .module)
        case "this instruction may not have arrived; resend it if needed":
            String(localized: "this instruction may not have arrived; resend it if needed", bundle: .module)
        // Why a launch failed, or ended.
        case "bound to a session it didn't start": String(localized: "bound to a session it didn't start", bundle: .module)
        case "not confirmed in time": String(localized: "not confirmed in time", bundle: .module)
        case "the session bypasses permission prompts (bypassPermissions)":
            String(localized: "the session bypasses permission prompts (bypassPermissions)", bundle: .module)
        case "the session never asks for approval": String(localized: "the session never asks for approval", bundle: .module)
        case "the session's sandbox can't be verified": String(localized: "the session's sandbox can't be verified", bundle: .module)
        case "the directory changed before the agent started":
            String(localized: "the directory changed before the agent started", bundle: .module)
        case "claude --bg didn't name the session it started":
            String(localized: "claude --bg didn't name the session it started", bundle: .module)
        case "codex exec ended": String(localized: "codex exec ended", bundle: .module)
        case "codex exec ended before the launch was confirmed":
            String(localized: "codex exec ended before the launch was confirmed", bundle: .module)
        case "its session was closed": String(localized: "its session was closed", bundle: .module)
        // Why a launch's stop failed, or Codex didn't resume a session.
        case "its process id isn't valid": String(localized: "its process id isn't valid", bundle: .module)
        case "its codex exec now runs another program": String(localized: "its codex exec now runs another program", bundle: .module)
        case "its codex exec couldn't be recognized": String(localized: "its codex exec couldn't be recognized", bundle: .module)
        case "processes couldn't be listed": String(localized: "processes couldn't be listed", bundle: .module)
        case "what its codex exec started still runs without it":
            String(localized: "what its codex exec started still runs without it", bundle: .module)
        case "its codex exec didn't end": String(localized: "its codex exec didn't end", bundle: .module)
        case "its turn didn't run": String(localized: "its turn didn't run", bundle: .module)
        case "it didn't start a turn within 2 minutes": String(localized: "it didn't start a turn within 2 minutes", bundle: .module)
        // Pairing.
        case "denrei pair is no longer waiting": String(localized: "denrei pair is no longer waiting", bundle: .module)
        case "denrei pair was stopped": String(localized: "denrei pair was stopped", bundle: .module)
        case "another pairing started meanwhile": String(localized: "another pairing started meanwhile", bundle: .module)
        case "the device was revoked meanwhile": String(localized: "the device was revoked meanwhile", bundle: .module)
        case "a device name has 1 to 64 characters and no control characters":
            String(localized: "a device name has 1 to 64 characters and no control characters", bundle: .module)
        default: nil
        }
    }
}
