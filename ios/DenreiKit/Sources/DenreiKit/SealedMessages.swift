import CryptoKit
import Foundation

// What the device sends to its Mac through the relay and what comes back: sealed messages to
// and from the host, and the signaling messages among them
// (docs/spec/05-protocol.md#signaling-messages).

/// Sealed one-shot messages between the device and a paired host, through the relay.
public enum SealedMessage {
    public enum Failure: Error, Equatable, Sendable, CustomStringConvertible {
        /// No usable grant of the host's for this device.
        case noGrant
        /// The message wouldn't fit a relay request.
        case tooLarge
        /// The device doesn't know its enrollment with the host yet (a host stored before
        /// it was kept): sealed messages wait until a channel's `welcome` gives it.
        case noEnrollment
        /// The message isn't a JSON object.
        case notAnObject
        case crypto(DenreiError)

        public var description: String {
            switch self {
            case .noGrant: "the Mac has given this device no usable grant for the relay"
            case .tooLarge: "too large for the relay"
            case .noEnrollment: "this device needs to connect to the Mac once before it can reach it over the internet"
            case .notAnObject: "not a JSON object"
            case .crypto(let e): "cannot seal the message: \(e)"
            }
        }
    }

    /// Seals `message` (a JSON object: a signaling message) to `host`, with the device's
    /// `enrollment` added, as a relay request's `message`.
    public static func toHost(_ message: Data, host: PairedHost, keys: DeviceKeys) throws(Failure) -> String {
        guard let object = try? JSONDecoder().decode([String: JSONValue].self, from: message) else {
            throw .notAnObject
        }
        guard let enrollment = host.enrollment else { throw .noEnrollment }
        guard let payload = withEnrollment(message, enrollment), object["enrollment"] == nil else {
            throw .notAnObject
        }
        return try seal(payload, hostID: host.id, boxKey: host.boxKey, keys: keys)
    }

    /// Seals `payload` to the host `hostID` whose box key is `boxKey`, as a relay request's
    /// `message`.
    static func seal(
        _ payload: Data, hostID: KeyID, boxKey: P256.KeyAgreement.PublicKey, keys: DeviceKeys
    ) throws(Failure) -> String {
        let sealed: Data
        do {
            sealed = try Sealed.seal(
                .command, hostID: hostID, deviceID: keys.id, signer: keys.signer, recipient: boxKey, payload: payload)
        } catch {
            throw .crypto(error)
        }
        let text = RelayMessage.text(deviceID: keys.id, sealed: sealed)
        guard text.utf8.count <= RelayMessage.maxText else { throw .tooLarge }
        return text
    }

    /// `message`, a JSON object, with `"enrollment": enrollment` as its first member. The rest
    /// stays as it was, byte for byte (no number is read and written again).
    static func withEnrollment(_ message: Data, _ enrollment: Int64) -> Data? {
        let bytes = [UInt8](message)
        guard let open = bytes.firstIndex(where: { !(Self.whitespace.contains($0)) }), bytes[open] == UInt8(ascii: "{"),
              let next = bytes[(open + 1)...].firstIndex(where: { !(Self.whitespace.contains($0)) })
        else { return nil }
        let member = Data("\"enrollment\":\(enrollment)".utf8)
        let separator = bytes[next] == UInt8(ascii: "}") ? Data() : Data(",".utf8)
        return Data(bytes[...open]) + member + separator + Data(bytes[(open + 1)...])
    }

    private static let whitespace: Set<UInt8> = [0x20, 0x09, 0x0a, 0x0d]

    /// Opens a reply (base64url of a sealed message) from the host whose pinned key is
    /// `hostKey`, and checks the host's signature inside.
    public static func fromHost(
        _ reply: String, hostKey: P256.Signing.PublicKey, deviceID: KeyID, box: P256.KeyAgreement.PrivateKey
    ) throws(DenreiError) -> Data {
        let sealed = try Base64URL.decode(reply)
        return try Sealed.open(
            .push, hostID: KeyID(publicKey: hostKey), deviceID: deviceID, sender: hostKey, recipient: box, sealed: sealed)
    }
}

/// Signaling messages: each has `id` (16 random bytes) and `expires` (at most 10 minutes
/// ahead).
public enum Signal: Sendable, Equatable {
    /// `rtc.answer`: the host's `ice` for the device's attempt (16 bytes).
    case rtcAnswer(attempt: Data, ice: Ice)
    /// `rtc.reject`: the host turned the attempt down (`busy`, `revoked`, `pairing_closed`).
    case rtcReject(attempt: Data, code: String)
    /// `unpaired`: the host removed this device, as of `enrollment` (the device acts on it
    /// only if that is the enrollment it holds).
    case unpaired(enrollment: Int64)
    /// `unpaired.ack`: the host took this device's `unpaired` for `enrollment`.
    case unpairedAck(enrollment: Int64)
    /// A message this version doesn't act on.
    case other(String)

    /// The codes of `rtc.reject` (docs/spec/05-protocol.md#signaling-messages).
    static let rejectCodes: Set<String> = ["busy", "revoked", "pairing_closed", "unreachable"]

    /// Reads a signaling message from the host, if it is fresh: not expired, not expiring too
    /// late, and with an id `guard` hasn't seen.
    public static func parse(_ json: Data, now: UInt64, replay guard_: inout ReplayGuard) -> Signal? {
        guard let message = try? JSONDecoder().decode(Message.self, from: json) else { return nil }
        guard let id = message.id.flatMap({ try? Base64URL.decode($0) }), id.count == 16, let expires = message.expires,
              guard_.accept(id: id, expires: expires, now: now)
        else { return nil }
        switch message.t {
        case "rtc.answer":
            // A malformed ice drops the message (docs/spec/05-protocol.md#signaling-messages).
            guard let attempt = message.attempt, let object = message.ice, let ice = try? Ice(value: object)
            else { return nil }
            return .rtcAnswer(attempt: attempt, ice: ice)
        case "rtc.reject":
            // A code this version doesn't know drops the message.
            guard let attempt = message.attempt, let code = message.code, Signal.rejectCodes.contains(code)
            else { return nil }
            return .rtcReject(attempt: attempt, code: code)
        case "unpaired":
            guard let enrollment = message.enrollment else { return nil }
            return .unpaired(enrollment: enrollment)
        case "unpaired.ack":
            guard let enrollment = message.enrollment else { return nil }
            return .unpairedAck(enrollment: enrollment)
        default:
            return .other(message.t)
        }
    }

    private struct Message: Decodable {
        let t: String
        let id: String?
        let expires: UInt64?
        /// 16 bytes.
        let attempt: Data?
        let ice: JSONValue?
        let code: String?
        let enrollment: Int64?

        enum CodingKeys: String, CodingKey {
            case t, id, expires, attempt, ice, code, enrollment
        }

        init(from decoder: any Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            t = try c.decode(String.self, forKey: .t)
            id = try? c.decodeIfPresent(String.self, forKey: .id)
            expires = try? c.decodeIfPresent(UInt64.self, forKey: .expires)
            attempt = (try? c.decodeIfPresent(String.self, forKey: .attempt))
                .flatMap { try? Base64URL.decode($0) }.flatMap { $0.count == 16 ? $0 : nil }
            ice = try? c.decodeIfPresent(JSONValue.self, forKey: .ice)
            code = try? c.decodeIfPresent(String.self, forKey: .code)
            enrollment = try? c.decodeIfPresent(Int64.self, forKey: .enrollment)
        }
    }
}

/// The signaling messages the device sends, as JSON: each with a fresh `id`, and `expires`
/// 8 minutes ahead.
public enum SignalMessage {
    /// How far ahead a signaling message expires: below the host's 10-minute window, with
    /// room for clock differences.
    public static let lifetime: UInt64 = 480

    /// `unpaired`: this device unpaired itself from the host. `SealedMessage.toHost` adds the
    /// enrollment.
    public static func unpaired(now: UInt64 = unixNow()) -> Data {
        message("unpaired", now: now, [])
    }

    private static func message(_ t: String, now: UInt64, _ fields: [(String, JSONText)]) -> Data {
        let head: [(String, JSONText)] = [
            ("t", .string(t)), ("id", .string(randomMessageID())), ("expires", .uint(now + lifetime)),
        ]
        return Data(JSONText.object(head + fields).serialized.utf8)
    }
}

/// The ids of signaling messages seen, kept until they would be dropped anyway. Codable, so
/// it can outlive the process.
public struct ReplayGuard: Sendable, Codable, Equatable {
    /// Ids are remembered this long; messages expire at most this far ahead.
    static let window: UInt64 = 600
    /// Allowed difference between the host's clock and the device's.
    static let clockSkew: UInt64 = 60
    static let maxSeen = 4096

    private var seen: [Data: UInt64] = [:]

    public init() {}

    /// Stored as base64url ids and the times they are kept until.
    public init(from decoder: any Decoder) throws {
        let stored = try decoder.singleValueContainer().decode([String: UInt64].self)
        for (id, until) in stored.prefix(Self.maxSeen) {
            if let bytes = try? Base64URL.decode(id) { seen[bytes] = until }
        }
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.singleValueContainer()
        try c.encode(Dictionary(uniqueKeysWithValues: seen.map { (Base64URL.encode($0.key), $0.value) }))
    }

    /// Drops the ids no longer needed.
    public mutating func prune(now: UInt64) {
        seen = seen.filter { $0.value > now }
    }

    /// How many ids are kept.
    public var count: Int { seen.count }

    func contains(_ id: Data) -> Bool { seen[id] != nil }

    mutating func insert(_ id: Data, until: UInt64) { seen[id] = until }

    /// Whether a message with `id` and `expires` is new and not expired; remembers its id.
    public mutating func accept(id: Data, expires: UInt64, now: UInt64) -> Bool {
        guard expires > now, expires <= now + Self.window + Self.clockSkew else { return false }
        seen = seen.filter { $0.value > now }
        guard seen[id] == nil, seen.count < Self.maxSeen else { return false }
        seen[id] = max(expires, now + Self.window)
        return true
    }
}
