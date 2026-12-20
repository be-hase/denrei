import CryptoKit
import Foundation

// What the device sends and receives as pushes: sealed messages to and from the host, the
// signaling messages that carry push addresses (docs/spec/05-protocol.md#signaling-messages),
// and the gateway's bind challenge.

/// What a received push carries, read from its `denrei` content. Everything in it is untrusted
/// until a seal and signature check out.
public enum PushPayload: Sendable, Equatable {
    /// The gateway's bind challenge: `c` (32 bytes) and its time `t`.
    case bindChallenge(c: Data, t: UInt64)
    /// A sealed message from the peer whose id is `from`.
    case sealed(from: String, sealed: Data)

    /// Longest sealed text taken from a push.
    static let maxSealedText = 8 * 1024

    /// Reads the `denrei` content of a push (`userInfo` of a remote notification). `nil` for
    /// anything else.
    public init?(_ userInfo: [AnyHashable: Any]) {
        guard let denrei = userInfo["denrei"] as? [String: Any], (denrei["v"] as? NSNumber)?.intValue == 1 else { return nil }
        if let bind = denrei["bind"] as? [String: Any] {
            guard let text = bind["c"] as? String, let c = try? Base64URL.decode(text), c.count == 32,
                  let t = (bind["t"] as? NSNumber)?.int64Value, t >= 0
            else { return nil }
            self = .bindChallenge(c: c, t: UInt64(t))
            return
        }
        guard let from = denrei["f"] as? String, from.count <= 64, let text = denrei["s"] as? String,
              text.utf8.count <= Self.maxSealedText, let sealed = try? Base64URL.decode(text)
        else { return nil }
        self = .sealed(from: from, sealed: sealed)
    }
}

/// Sealed one-shot messages between the device and a paired host, as pushes.
public enum SealedPush {
    public enum Failure: Error, Equatable, Sendable, CustomStringConvertible {
        /// No usable address of the host's for this device.
        case noAddress
        /// The push wouldn't fit the gateway's budgets; send it over a channel instead.
        case tooLarge
        /// A command that goes only over a channel (a launch).
        case channelOnly
        /// The device doesn't know its enrollment with the host yet (a host stored before
        /// it was kept): sealed messages wait until a channel's `welcome` gives it.
        case noEnrollment
        /// The message isn't a JSON object.
        case notAnObject
        case crypto(DenreiError)

        public var description: String {
            switch self {
            case .noAddress: "the Mac has given this device no usable push address"
            case .tooLarge: "too large for a push"
            case .channelOnly: "launches, images and their transfers are sent only over a channel"
            case .noEnrollment: "this device needs to connect to the Mac once before it can reach it by push"
            case .notAnObject: "not a JSON object"
            case .crypto(let e): "cannot seal the message: \(e)"
            }
        }
    }

    /// Seals `message` (a JSON object: a command or a signaling message) to `host`, with the
    /// device's `enrollment` added, and wraps it as a `sealed` push request with the host's
    /// address for this device, signed with the device key. Checks both budgets.
    public static func toHost(
        _ message: Data, host: PairedHost, keys: DeviceKeys, urgent: Bool, now: UInt64 = unixNow()
    ) throws(Failure) -> PushBody {
        guard let object = try? JSONDecoder().decode([String: JSONValue].self, from: message) else {
            throw .notAnObject
        }
        if object["t"] == .string("cmd"), Command.channelOnly(object) { throw .channelOnly }
        guard let enrollment = host.enrollment else { throw .noEnrollment }
        guard let address = host.usableHostPush(device: keys.signer.publicKey, now: now) else { throw .noAddress }
        // A command says the revision it is written in: this build writes revision 1 only.
        let command = object["t"] == .string("cmd")
        guard let payload = withEnrollment(message, enrollment, revision: command ? Revisions.current : nil),
              object["enrollment"] == nil, !command || object["rev"] == nil
        else {
            throw .notAnObject
        }
        let sealed: Data
        do {
            sealed = try Sealed.seal(
                .command, hostID: host.id, deviceID: keys.id, signer: keys.signer, recipient: host.boxKey,
                payload: payload)
        } catch {
            throw .crypto(error)
        }
        let text = Base64URL.encode(sealed)
        let from = keys.id.text
        let request = RequestBody(
            kind: "sealed", urgent: urgent, from: from, expires: min(now + PushLifetime.request, address.expires),
            payload: .string(text))
        let body: PushBody
        do { body = try PushBody(sender: keys.signer, address: address.signed, request: request) } catch {
            throw .crypto(error)
        }
        guard PushBudget.fits(body, app: address.binding.app, urgent: urgent, from: from, sealed: text) else {
            throw .tooLarge
        }
        return body
    }

    /// `message`, a JSON object, with `"enrollment": enrollment` as its first member, and
    /// `"rev": revision` after it when given. The rest stays as it was, byte for byte (no
    /// number is read and written again).
    static func withEnrollment(_ message: Data, _ enrollment: Int64, revision: Int64? = nil) -> Data? {
        let bytes = [UInt8](message)
        guard let open = bytes.firstIndex(where: { !(Self.whitespace.contains($0)) }), bytes[open] == UInt8(ascii: "{"),
              let next = bytes[(open + 1)...].firstIndex(where: { !(Self.whitespace.contains($0)) })
        else { return nil }
        let member = Data(("\"enrollment\":\(enrollment)" + (revision.map { ",\"rev\":\($0)" } ?? "")).utf8)
        let separator = bytes[next] == UInt8(ascii: "}") ? Data() : Data(",".utf8)
        return Data(bytes[...open]) + member + separator + Data(bytes[(open + 1)...])
    }

    private static let whitespace: Set<UInt8> = [0x20, 0x09, 0x0a, 0x0d]

    /// Opens a sealed push from `host`, and checks the host's signature inside.
    public static func fromHost(
        _ sealed: Data, host: PairedHost, deviceID: KeyID, box: P256.KeyAgreement.PrivateKey
    ) throws(DenreiError) -> Data {
        try Sealed.open(.push, hostID: host.id, deviceID: deviceID, sender: host.key, recipient: box, sealed: sealed)
    }
}

/// Signaling messages: each has `id` (16 random bytes) and `expires` (at most 10 minutes
/// ahead).
public enum Signal: Sendable, Equatable {
    /// `host.address`: the Mac app's new address for this device, and the discovery key it
    /// was issued with, with its epoch.
    case hostAddress(push: Signed, discoveryKey: DiscoveryKey)
    /// `address.ack`: the host acknowledges this device's address in `slot`.
    case addressAck(slot: String, gen: UInt64)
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
    static let rejectCodes: Set<String> = ["busy", "revoked", "pairing_closed"]

    /// Reads a signaling message from the host, if it is fresh: not expired, not expiring too
    /// late, and with an id `guard` hasn't seen.
    public static func parse(_ json: Data, now: UInt64, replay guard_: inout ReplayGuard) -> Signal? {
        guard let message = try? JSONDecoder().decode(Message.self, from: json) else { return nil }
        guard let id = message.id.flatMap({ try? Base64URL.decode($0) }), id.count == 16, let expires = message.expires,
              guard_.accept(id: id, expires: expires, now: now)
        else { return nil }
        switch message.t {
        case "host.address":
            // All always come together: the address, and the key it was issued with and its
            // epoch.
            guard let push = message.push, let key = DiscoveryKey(key: message.discoveryKey, epoch: message.discoveryEpoch)
            else { return nil }
            return .hostAddress(push: push, discoveryKey: key)
        case "address.ack":
            guard let slot = message.slot, let gen = message.gen else { return nil }
            return .addressAck(slot: slot, gen: gen)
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
        let push: Signed?
        let discoveryKey: String?
        let discoveryEpoch: UInt64?
        let slot: String?
        let gen: UInt64?
        /// 16 bytes.
        let attempt: Data?
        let ice: JSONValue?
        let code: String?
        let enrollment: Int64?

        enum CodingKeys: String, CodingKey {
            case t, id, expires, push, slot, gen, attempt, ice, code, enrollment
            case discoveryKey = "discovery_key"
            case discoveryEpoch = "discovery_epoch"
        }

        init(from decoder: any Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            t = try c.decode(String.self, forKey: .t)
            id = try? c.decodeIfPresent(String.self, forKey: .id)
            expires = try? c.decodeIfPresent(UInt64.self, forKey: .expires)
            push = try? c.decodeIfPresent(Signed.self, forKey: .push)
            discoveryKey = try? c.decodeIfPresent(String.self, forKey: .discoveryKey)
            discoveryEpoch = try? c.decodeIfPresent(UInt64.self, forKey: .discoveryEpoch)
            slot = try? c.decodeIfPresent(String.self, forKey: .slot)
            gen = try? c.decodeIfPresent(UInt64.self, forKey: .gen)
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
    /// `push.addresses`: the device's new push addresses, by slot.
    public static func pushAddresses(_ addresses: [String: Signed], now: UInt64 = unixNow()) -> Data {
        message("push.addresses", now: now, [
            ("addresses", .object(addresses.keys.sorted().map { ($0, addresses[$0]!.json) })),
        ])
    }

    /// `address.ack`: acknowledges the host's address in `slot` (`mac`).
    public static func addressAck(slot: String, gen: UInt64, now: UInt64 = unixNow()) -> Data {
        message("address.ack", now: now, [("slot", .string(slot)), ("gen", .uint(gen))])
    }

    /// `unpaired`: this device unpaired itself from the host. `reply` is its address for the
    /// host, where the `unpaired.ack` goes. `SealedPush.toHost` adds the enrollment.
    public static func unpaired(reply: Signed?, now: UInt64 = unixNow()) -> Data {
        message("unpaired", now: now, reply.map { [("reply", $0.json)] } ?? [])
    }

    /// `unpaired.ack`: the device took the host's `unpaired`. `SealedPush.toHost` adds the
    /// enrollment.
    public static func unpairedAck(now: UInt64 = unixNow()) -> Data {
        message("unpaired.ack", now: now, [])
    }

    private static func message(_ t: String, now: UInt64, _ fields: [(String, JSONText)]) -> Data {
        let head: [(String, JSONText)] = [
            ("t", .string(t)), ("id", .string(PushBody.randomID())), ("expires", .uint(now + PushLifetime.request)),
        ]
        return Data(JSONText.object(head + fields).serialized.utf8)
    }
}

/// The ids of signaling messages seen, kept until they would be dropped anyway. Codable, so
/// it can outlive the process (a push may wake the app anew each time).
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

// MARK: - The host's address for this device

/// What became of an address received for a slot.
public enum AddressUpdate: Sendable, Equatable {
    /// Newer than the one held, and kept: acknowledge `gen`.
    case new(gen: UInt64)
    /// The generation held already: acknowledge it again, so a lost acknowledgement doesn't
    /// stall renewal.
    case same(gen: UInt64)
    /// Older, invalid, or not for this device: ignored.
    case ignored
}

extension PairedHost {
    /// The slot of the Mac app's address, as `address.ack` names it.
    public static let hostSlot = "mac"

    /// The generation of the Mac app's address held, also after it was dropped.
    public var hostPushGen: UInt64? {
        hostPush.flatMap { try? $0.decode(AddressBody.self) }?.gen
    }

    /// Keeps the Mac app's address for this device (from the pairing answer, `welcome`,
    /// `host` or a `host.address` push), if it is the host's own for `device`, valid, and
    /// not older than the one held (per slot, the highest `gen` wins).
    public mutating func update(hostPush signed: Signed?, device: P256.Signing.PublicKey, now: UInt64 = unixNow()) -> AddressUpdate {
        guard let signed, let address = try? Address(signed),
              address.fits(owner: key, sender: device, app: Self.hostSlot, now: now)
        else { return .ignored }
        let gen = address.body.gen
        if let held = hostPushGen {
            if gen < held { return .ignored }
            if gen == held { return .same(gen: gen) }
        }
        hostPush = signed
        hostPushGone = false
        return .new(gen: gen)
    }

    /// The Mac app's address for this device, if it can be used now: never while the host
    /// uses the local network only.
    public func usableHostPush(device: P256.Signing.PublicKey, now: UInt64 = unixNow()) -> Address? {
        guard !localOnly, !hostPushGone, let signed = hostPush, let address = try? Address(signed),
              address.fits(owner: key, sender: device, app: Self.hostSlot, now: now)
        else { return nil }
        return address
    }

    /// Keeps the Mac app's address and the discovery key from a message that carries them
    /// (`welcome`, `host` or a `host.address` push), each by its own rule: the address by its
    /// `gen`, the key by its epoch. True in `changed` if the host changed.
    public mutating func update(
        hostAddress signed: Signed?, discoveryKey key: DiscoveryKey?, device: P256.Signing.PublicKey,
        now: UInt64 = unixNow()
    ) -> (AddressUpdate, changed: Bool) {
        let keyChanged = update(discoveryKey: key)
        let result = update(hostPush: signed, device: device, now: now)
        if case .new = result { return (result, true) }
        return (result, keyChanged)
    }

    /// The gateway answered `410` for the address with this `sig`: it isn't used again, and
    /// only a newer one replaces it. True if that was the address held.
    public mutating func hostPushGone(sig: String) -> Bool {
        guard hostPush?.sig == sig, !hostPushGone else { return false }
        hostPushGone = true
        return true
    }
}
