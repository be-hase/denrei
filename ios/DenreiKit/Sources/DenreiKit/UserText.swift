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
        default: why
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
        static let pairAgain = "this Mac can't be found on the local network until it is paired again"
        public static let networkChanged = "the network changed"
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
            String(localized: "The Mac refused the image: \(message ?? code)", bundle: .module)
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
        func pick(_ english: String, _ localized: @autoclosure () -> String) -> String? {
            matching(alert.body, english, AlertContent.maxBody, localized())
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
        case (.problem, .promptState?):
            return pick("Check the session at the Mac", String(localized: "Check the session at the Mac", bundle: .module))
        default: return nil
        }
    }
}

/// Why a session's remote control went off (`session.disconnected`'s `reason`).
public enum DisconnectReason {
    /// In the app's language, when it is one this version knows.
    public static func userText(_ reason: String) -> String {
        switch reason {
        case "turned off at the PC": String(localized: "turned off at the Mac", bundle: .module)
        case "turned off from a device": String(localized: "turned off from a device", bundle: .module)
        case "turned off with denrei off": String(localized: "turned off with denrei off", bundle: .module)
        case "the launch couldn't be confirmed": String(localized: "the launch couldn't be confirmed", bundle: .module)
        case "the session ended": String(localized: "the session ended", bundle: .module)
        case "unsafe permission mode": String(localized: "unsafe permission mode", bundle: .module)
        default: reason
        }
    }
}
