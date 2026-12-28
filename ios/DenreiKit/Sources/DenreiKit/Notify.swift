import CryptoKit
import Foundation

// Notifications (docs/spec/04-transport.md#notifications): the address this device gives each
// Mac, what it tells the Mac with `notify.set`, and what a notification says.

/// What the user wants to be told of a Mac's work. The kinds in each are the Mac's
/// (docs/spec/04-transport.md#what-a-notification-says).
public enum NotifyGroup: String, Codable, CaseIterable, Sendable {
    /// The work waits for the user: an approval, a question, a failure, an instruction that
    /// wasn't delivered.
    case answer
    /// A turn ended.
    case done
}

extension Set<NotifyGroup> {
    /// Always in the same order.
    public var inOrder: [NotifyGroup] { NotifyGroup.allCases.filter(contains) }
}

/// The app's push token, and where it is good.
public struct PushToken: Equatable, Sendable {
    /// The APNs environment a token belongs to.
    public enum Environment: String, Sendable {
        case development
        case production
    }

    public var token: Data
    /// The app's bundle identifier.
    public var app: String
    public var environment: Environment

    public init(token: Data, app: String, environment: Environment) {
        self.token = token
        self.app = app
        self.environment = environment
    }
}

/// How a Mac that opens no connection to the internet reaches a hub.
public struct NotifyHub: Equatable, Sendable {
    public let key: P256.Signing.PublicKey
    public let boxKey: P256.KeyAgreement.PublicKey
    /// This device's enrollment with the hub.
    public let enrollment: Int64
    /// `ip:port` and `[ip]:port`.
    public let addresses: [String]

    public static func == (a: Self, b: Self) -> Bool {
        a.key.sec1 == b.key.sec1 && a.boxKey.x963Representation == b.boxKey.x963Representation
            && a.enrollment == b.enrollment && a.addresses == b.addresses
    }
}

/// What this device says with `notify.set`: which notifications it wants from a Mac, and
/// where they go.
public struct NotifySet: Hashable, Sendable {
    public struct Hub: Codable, Hashable, Sendable {
        /// The hub's signing and box keys, base64url.
        public let host: String
        public let box: String
        public let addresses: [String]

        private enum CodingKeys: String, CodingKey {
            case host, box
            case addresses = "addrs"
        }
    }

    public let on: [NotifyGroup]
    public let address: Signed?
    /// The key that what a notification says is sealed to, base64url.
    public let key: String?
    public let hubs: [Hub]

    /// No notifications: the Mac forgets the address.
    public static let off = NotifySet(on: [], address: nil, key: nil, hubs: [])
}

/// Makes the address one Mac may send this device's notifications to.
public enum NotifyAddress {
    static let context = Data("denrei-notify-address/1".utf8)
    static let tokenLabel = Data("denrei-notify-token/1".utf8)
    /// How long an address is good for, in seconds (30 days). Every connection gives a new one.
    public static let lifetime: UInt64 = 30 * 86_400
    /// The most hubs an address names.
    public static let maxHubs = 4

    /// What the token is sealed under: it opens only in an address this device signed.
    static func tokenInfo(device: String) -> Data {
        tokenLabel + withUnsafeBytes(of: UInt16(device.utf8.count).bigEndian) { Data($0) } + Data(device.utf8)
    }

    static func seal(token: Data, device: String, gateway: P256.KeyAgreement.PublicKey) throws(DenreiError) -> String {
        do {
            var sender = try HPKE.Sender(recipientKey: gateway, ciphersuite: Sealed.suite, info: tokenInfo(device: device))
            return Base64URL.encode(try sender.encapsulatedKey + sender.seal(token))
        } catch {
            throw .crypto
        }
    }

    /// The JSON of an address, its fields in the order the Mac writes them.
    static func body(
        device: String, host: String, enrollment: Int64, push: PushToken, sealed token: String,
        hubs: [(host: String, enrollment: Int64)], expires: UInt64
    ) -> JSONText {
        var fields: [(String, JSONText)] = [
            ("v", .uint(1)), ("device", .string(device)), ("host", .string(host)), ("enrollment", .int(enrollment)),
            ("service", .string("apns")), ("app", .string(push.app)), ("env", .string(push.environment.rawValue)),
            ("token", .string(token)),
        ]
        if !hubs.isEmpty {
            fields.append(("hubs", .array(hubs.map {
                .object([("host", .string($0.host)), ("enrollment", .int($0.enrollment))])
            })))
        }
        fields.append(("expires", .uint(expires)))
        return .object(fields)
    }

    /// What tells `host` to notify this device of `groups`, through `hubs` if it opens no
    /// connection to the internet itself. `key` is the device's notification key, `gateway`
    /// the one tokens are sealed to.
    public static func set(
        _ groups: [NotifyGroup], host: P256.Signing.PublicKey, enrollment: Int64, push: PushToken,
        key: P256.KeyAgreement.PublicKey, gateway: P256.KeyAgreement.PublicKey, hubs: [NotifyHub] = [],
        signer: some MessageSigner, now: UInt64 = unixNow()
    ) throws(DenreiError) -> NotifySet {
        let device = Base64URL.encode(signer.publicKey.sec1)
        let hubs = hubs.prefix(maxHubs).map { ($0, Base64URL.encode($0.key.sec1)) }
        let body = body(
            device: device, host: Base64URL.encode(host.sec1), enrollment: enrollment, push: push,
            sealed: try seal(token: push.token, device: device, gateway: gateway),
            hubs: hubs.map { ($1, $0.enrollment) }, expires: now + lifetime)
        return NotifySet(
            on: groups, address: try Signed.seal(body, signer: signer, context: context),
            key: Base64URL.encode(key.x963Representation),
            hubs: hubs.map { .init(host: $1, box: Base64URL.encode($0.boxKey.x963Representation), addresses: $0.addresses) })
    }

    /// The gateway's notification key, as the build has it (base64url).
    public static func gatewayKey(_ text: String) throws(DenreiError) -> P256.KeyAgreement.PublicKey {
        try P256.KeyAgreement.PublicKey(sec1: Base64URL.decode(text))
    }
}

/// What a notification says, opened.
public struct NotifyContent: Decodable, Equatable, Sendable {
    /// Why the user is told. One this version doesn't know shows no more than the fixed text.
    public enum Reason: String, Sendable {
        case approval
        case question
        case failed
        case undelivered
        case done

        /// The group the user turns it on and off with.
        public var group: NotifyGroup { self == .done ? .done : .answer }
    }

    /// Names what happened, the same in every try.
    public let event: String
    /// When it happened. Unix time, seconds.
    public let t: UInt64
    /// This device's enrollment with the Mac.
    public let enrollment: Int64
    public let session: String
    /// `nil` for one this version doesn't know.
    public let reason: Reason?
    public let title: String?

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        event = try c.req("event")
        t = try c.req("t")
        enrollment = try c.req("enrollment")
        session = try c.req("s")
        reason = Reason(rawValue: try c.req("reason"))
        title = c.opt("title")
    }

    /// Opens a notification's `message`: sealed to this device's notification key, and signed
    /// inside by the Mac whose key is `host`.
    public static func open(
        _ message: String, host: P256.Signing.PublicKey, device: KeyID, key: P256.KeyAgreement.PrivateKey
    ) throws(DenreiError) -> NotifyContent {
        let json = try Sealed.open(
            .notify, hostID: KeyID(publicKey: host), deviceID: device, sender: host, recipient: key,
            sealed: Base64URL.decode(message))
        do { return try JSONDecoder().decode(Self.self, from: json) } catch { throw .malformed("notification") }
    }
}
