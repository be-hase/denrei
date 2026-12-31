import DenreiKit
import Foundation

/// Why something with a Mac didn't work, as the device core says it
/// (`daemon/crates/denrei-device/src/fail.rs`): a `code` with its values.
nonisolated struct ConnectionFailed: Error, Equatable, CustomStringConvertible {
    let error: JSONValue

    init(_ error: JSONValue) { self.error = error }
    init(_ code: String) { error = .object(["code": .string(code)]) }
    init(_ code: String, why: String) { error = .object(["code": .string(code), "why": .string(why)]) }

    init(outdated side: TooOld) { error = .object(["code": .string("outdated"), "side": .string(side.rawValue)]) }

    static let closed = Self("closed")
    static let notConnected = Self("not_connected")
    static let disconnected = Self("disconnected")
    static let timeout = Self("timeout")
    /// No channel takes a message this long.
    static let tooLarge = Self("channel", why: "too large")
    static let noKeys = Self("unexpected", why: "no device keys")

    /// The device core's `why` while the app has no access to the local network (its `paths.rs`).
    private static let noAccess = "local network access is off for this app"

    subscript(field: String) -> String? {
        if case .object(let o) = error, case .string(let text)? = o[field] { text } else { nil }
    }

    var code: String { self["code"] ?? "" }

    /// The connection was refused in cleartext, which anyone on the network could have sent: shown,
    /// never acted on.
    var refused: Bool { code == "aborted" }

    /// For the log.
    var description: String {
        (try? JSONEncoder().encode(error)).map { String(decoding: $0, as: UTF8.self) } ?? code
    }
}

/// Which side is too old for the other.
nonisolated enum TooOld: String, Decodable, Equatable {
    case app, mac
}

/// Where on the way to a Mac connecting failed, as far as the error tells.
nonisolated struct Broke: Decodable, Equatable {
    enum Place: String, Decodable {
        case device
        /// Right after the device.
        case start
        /// Between the device and the first Mac.
        case way
        /// The Mac that the other is reached through.
        case hub
        /// From that one to the other.
        case onward
        case mac
    }
    enum Network: String, Decodable { case local, internet }

    let at: Place?
    let over: Network?
}

extension ConnectionFailed {
    /// Where on the way it was, `throughHub` or not.
    @MainActor func broke(throughHub: Bool) -> Broke {
        SessionCore.ask(CoreCall("broke", ["error": error, "hub": throughHub])) ?? Broke(at: nil, over: nil)
    }

    /// The side that is too old for the other, when that is why.
    @MainActor var outdated: TooOld? {
        let side: TooOld?? = SessionCore.ask(CoreCall("outdated", with: error))
        return side ?? nil
    }

    /// How the core has the words for it, or what the iPhone says in its place.
    @MainActor func words(for asked: Asked) -> Said {
        if asked == .pair, let own = pairing { return own }
        return SessionCore.ask(CoreCall("refusal", ["failed": CoreCall("connection", with: error), "asked": asked]))
            ?? .plain(description)
    }

    /// What the pairing sheet says of its own.
    @MainActor private var pairing: Said? {
        switch code {
        case "network":
            let why = self["why"] ?? ""
            let said: Said = why == Self.noAccess ? .known("local network access is off for Denrei", []) : .plain(why)
            return .plain(String(localized: "Can't reach the Mac: \(said.text). If local network access is off for Denrei, turn it on in Settings."))
        case "pairing_refused" where self["why"] == "cancelled":
            guard case .object(let o) = error, case .object(let detail)? = o["detail"],
                  detail["code"] == .string("cancelled_on_device") else { return .known("Cancelled on the Mac.", []) }
            return nil
        default: return nil
        }
    }
}
