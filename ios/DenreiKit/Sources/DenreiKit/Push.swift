import CryptoKit
import Foundation

// Push gateway objects: bindings, push addresses and push requests, and the byte strings that
// are signed for them (docs/spec/04-transport.md#canonical-forms).

/// The context strings that signatures over push objects start with.
public enum PushContext {
    public static let binding = Data("denrei-binding/1".utf8)
    public static let address = Data("denrei-push-address/1".utf8)
    public static let request = Data("denrei-push-request/1".utf8)
    public static let bindConfirm = Data("denrei-bind-confirm/1".utf8)
    public static let bindRenew = Data("denrei-bind-renew/1".utf8)
    public static let bindChild = Data("denrei-bind-child/1".utf8)
    static let pairPush = Data("denrei-pair-push/1".utf8)
}

/// Lifetimes, in seconds.
public enum PushLifetime {
    /// A binding's lifetime.
    public static let binding: UInt64 = 400 * 86_400
    /// The longest an address a device issues lasts: how long a host the device has
    /// forgotten can still push to it.
    public static let address: UInt64 = 30 * 86_400
    /// How long the one-off address an internet pairing offer carries lasts
    /// (`PushRegistration.replyAddress`): the pairing's own 5 minutes, with room.
    public static let reply: UInt64 = 600
    /// Renew a binding once fewer than this many seconds remain.
    public static let renewBefore: UInt64 = 30 * 86_400
    /// How far ahead a push request (and a signaling message) expires: below the gateway's
    /// 600 s limit, with room for clock differences.
    public static let request: UInt64 = 480
}

/// The current time in Unix seconds.
public func unixNow(_ date: Date = .now) -> UInt64 {
    UInt64(max(0, date.timeIntervalSince1970.rounded(.down)))
}

// MARK: - Signed objects

/// A signed object as it travels: `body` is base64url of a JSON text, `sig` signs the ASCII
/// bytes of `body` after a context string. The body is verified before it is decoded, and
/// never re-encoded.
public struct Signed: Codable, Hashable, Sendable {
    public let body: String
    public let sig: String

    public init(body: String, sig: String) {
        self.body = body
        self.sig = sig
    }

    /// The `body.sig` form a pairing link carries (`pa`).
    public init(dotted text: String) throws(DenreiError) {
        let parts = text.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 2, !parts[0].isEmpty, !parts[1].isEmpty,
              (try? Base64URL.decode(String(parts[0]))) != nil, (try? Base64URL.decode(String(parts[1]))) != nil
        else { throw .encoding("signed object") }
        self.init(body: String(parts[0]), sig: String(parts[1]))
    }

    public var dotted: String { "\(body).\(sig)" }

    /// The bytes a signature covers: `context || body`.
    public func signedBytes(_ context: Data) -> Data { context + Data(body.utf8) }

    /// Decodes the body without checking any signature.
    public func decode<T: Decodable>(_ type: T.Type) throws(DenreiError) -> T {
        let json = try Base64URL.decode(body)
        do { return try JSONDecoder().decode(T.self, from: json) } catch { throw .malformed("signed body") }
    }

    /// Checks the P-256 signature over the body, then decodes it.
    public func open<T: Decodable>(_ type: T.Type, key: P256.Signing.PublicKey, context: Data) throws(DenreiError) -> T {
        try key.verify(try Base64URL.decode(sig), over: signedBytes(context))
        return try decode(T.self)
    }

    /// Signs a JSON object.
    static func seal(_ body: JSONText, signer: some MessageSigner, context: Data) throws(DenreiError) -> Signed {
        let text = Base64URL.encode(Data(body.serialized.utf8))
        let sig = try signer.signature(over: context + Data(text.utf8))
        return Signed(body: text, sig: Base64URL.encode(sig))
    }

    var json: JSONText { .object([("body", .string(body)), ("sig", .string(sig))]) }

    /// The JSON text of the object.
    public var jsonData: Data { Data(json.serialized.utf8) }
}

/// What the gateway signs when an app has proved it receives pushes at `token`. Only the
/// gateway checks its signature; apps read it for `expires` and pass it on as received.
public struct BindingBody: Decodable, Sendable, Equatable {
    public let v: Int
    /// The APNs token, lowercase hex.
    public let token: String
    /// `ios`, `ios-liveactivity`, `ios-start` or `mac`.
    public let app: String
    /// `sandbox` or `production`.
    public let env: String
    public let topic: String
    /// The owner's signing key, base64url of the SEC1 uncompressed point.
    public let owner: String
    public let issued: UInt64
    public let expires: UInt64

    public func ownerKey() throws(DenreiError) -> P256.Signing.PublicKey {
        try P256.Signing.PublicKey(sec1: Base64URL.decode(owner))
    }
}

/// `peer`, or `pair` for the address in a pairing link.
public enum Purpose: String, Codable, Sendable {
    case peer
    case pair
}

/// A recipient's permission for one sender to push to it.
public struct AddressBody: Decodable, Sendable {
    public let v: Int
    public let binding: Signed
    /// The one key that may sign requests with this address.
    public let sender: String
    public let purpose: Purpose
    public let gen: UInt64
    public let expires: UInt64
}

/// A push address whose owner's signature was checked.
public struct Address: Sendable {
    public let body: AddressBody
    public let binding: BindingBody
    public let signed: Signed

    /// Signs an address for `sender`, with the owner's binding. It expires no later than the
    /// binding.
    public static func issue(
        owner: some MessageSigner, binding: Signed, sender: P256.Signing.PublicKey, purpose: Purpose,
        gen: UInt64, expires: UInt64
    ) throws(DenreiError) -> Signed {
        let b = try binding.decode(BindingBody.self)
        guard b.owner == Base64URL.encode(owner.publicKey.sec1) else { throw .malformed("binding of another owner") }
        let body = JSONText.object([
            ("v", .int(1)),
            ("binding", binding.json),
            ("sender", .string(Base64URL.encode(sender.sec1))),
            ("purpose", .string(purpose.rawValue)),
            ("gen", .uint(gen)),
            ("expires", .uint(min(expires, b.expires))),
        ])
        return try Signed.seal(body, signer: owner, context: PushContext.address)
    }

    /// Checks the address's signature against its binding's owner. The binding's own
    /// signature is the gateway's to check.
    public init(_ signed: Signed) throws(DenreiError) {
        let unchecked = try signed.decode(AddressBody.self)
        let binding = try unchecked.binding.decode(BindingBody.self)
        body = try signed.open(AddressBody.self, key: try binding.ownerKey(), context: PushContext.address)
        self.binding = binding
        self.signed = signed
    }

    public func senderKey() throws(DenreiError) -> P256.Signing.PublicKey {
        try P256.Signing.PublicKey(sec1: Base64URL.decode(body.sender))
    }

    /// When it can no longer be used: its own expiry or its binding's.
    public var expires: UInt64 { min(body.expires, binding.expires) }

    /// Whether it may be used at `now` (Unix seconds).
    public func valid(at now: UInt64) -> Bool { now < expires }

    /// Whether it is `owner`'s address for `sender`, of a binding for `app`, usable at `now`.
    public func fits(owner: P256.Signing.PublicKey, sender: P256.Signing.PublicKey, app: String, now: UInt64) -> Bool {
        (try? binding.ownerKey())?.sec1 == owner.sec1 && (try? senderKey())?.sec1 == sender.sec1
            && body.purpose == .peer && binding.app == app && valid(at: now)
    }
}

/// The body of `POST /v1/push`'s `request`.
public struct RequestBody: Decodable, Sendable, Equatable {
    public var addressSig: String
    /// 16 random bytes, base64url.
    public var id: String
    /// `sealed`, `alert`, `background` or `liveactivity`.
    public var kind: String
    public var urgent: Bool?
    public var from: String?
    public var expires: UInt64
    public var collapse: String?
    public var alert: JSONValue?
    public var payload: JSONValue?

    public init(
        id: String = PushBody.randomID(), kind: String, urgent: Bool? = nil, from: String? = nil, expires: UInt64,
        collapse: String? = nil, alert: JSONValue? = nil, payload: JSONValue? = nil
    ) {
        addressSig = ""
        self.id = id
        self.kind = kind
        self.urgent = urgent
        self.from = from
        self.expires = expires
        self.collapse = collapse
        self.alert = alert
        self.payload = payload
    }

    private enum CodingKeys: String, CodingKey {
        case addressSig = "address_sig"
        case id, kind, urgent, from, expires, collapse, alert, payload
    }

    /// Absent optional fields are left out, not `null`.
    var json: JSONText {
        var fields: [(String, JSONText)] = [("address_sig", .string(addressSig)), ("id", .string(id)), ("kind", .string(kind))]
        if let urgent { fields.append(("urgent", .bool(urgent))) }
        if let from { fields.append(("from", .string(from))) }
        fields.append(("expires", .uint(expires)))
        if let collapse { fields.append(("collapse", .string(collapse))) }
        if let alert { fields.append(("alert", .value(alert))) }
        if let payload { fields.append(("payload", .value(payload))) }
        return .object(fields)
    }
}

extension JSONValue {
    /// Largest integer every JSON reader keeps exact (2^53 − 1).
    static let maxExactInteger: Int64 = (1 << 53) - 1

    /// Whether every number in it is an integer within ±(2^53 − 1), which serializes the
    /// same everywhere. Other numbers (fractions, exponents, larger integers) come out
    /// differently in different JSON writers.
    public var exactInJSON: Bool {
        switch self {
        case .null, .bool, .string: true
        case .integer(let n): n >= -Self.maxExactInteger && n <= Self.maxExactInteger
        case .number: false
        case .array(let items): items.allSatisfy(\.exactInJSON)
        case .object(let fields): fields.values.allSatisfy(\.exactInJSON)
        }
    }
}

/// The JSON body of `POST /v1/push`.
public struct PushBody: Sendable {
    public let address: Signed
    public let request: Signed

    /// Signs `request` for `address` with the sender's key, filling in `address_sig`.
    public init(sender: some MessageSigner, address: Signed, request: RequestBody) throws(DenreiError) {
        // Signed bytes must come out the same in every implementation: numbers only as
        // integers that every JSON reader keeps exact.
        guard [request.alert, request.payload].allSatisfy({ $0?.exactInJSON ?? true }) else {
            throw .malformed("a number that isn't an integer within ±(2^53 − 1)")
        }
        var request = request
        request.addressSig = address.sig
        self.address = address
        self.request = try Signed.seal(request.json, signer: sender, context: PushContext.request)
    }

    /// The JSON text sent to the gateway.
    public var jsonData: Data {
        Data(JSONText.object([("address", address.json), ("request", request.json)]).serialized.utf8)
    }

    /// A random 16-byte id, base64url.
    public static func randomID() -> String {
        Base64URL.encode((0..<16).map { _ in UInt8.random(in: .min ... .max) })
    }
}

// MARK: - Byte strings

public enum PushBytes {
    /// `lp(x)`: the UTF-8 length as 2 bytes big-endian, then the bytes.
    public static func lp(_ x: String) throws(DenreiError) -> Data {
        let bytes = Data(x.utf8)
        guard let n = UInt16(exactly: bytes.count) else { throw .tooLarge }
        return Data([UInt8(n >> 8), UInt8(n & 0xff)]) + bytes
    }

    static func u64(_ t: UInt64) -> Data {
        withUnsafeBytes(of: t.bigEndian) { Data($0) }
    }

    /// What the owner signs to confirm a challenge: the context, then the 32 raw bytes of `c`.
    public static func confirmMessage(_ c: Data) -> Data {
        PushContext.bindConfirm + c
    }

    /// What the owner signs to ask for a child binding of `token` for `app` under its own
    /// binding, whose `sig` text is `parentSig`.
    public static func childMessage(parentSig: String, app: String, token: String, t: UInt64) throws(DenreiError) -> Data {
        PushContext.bindChild + (try lp(parentSig)) + (try lp(app)) + (try lp(token)) + u64(t)
    }

    /// What the owner signs to renew a binding (`bindingSig` is the binding's `sig` text).
    public static func renewMessage(bindingSig: String, t: UInt64) throws(DenreiError) -> Data {
        PushContext.bindRenew + (try lp(bindingSig)) + u64(t)
    }

    /// The pairing push key, derived from the ticket secret `T`
    /// (docs/spec/06-security.md#pairing): `HKDF-SHA-256(salt = "denrei-pair-push/1", ikm = T,
    /// info = counter, 32)`, with the one-byte counter counting up from 0 until the scalar is
    /// a valid private key.
    public static func pairPushKey(ticket: Data) -> P256.Signing.PrivateKey {
        for counter in UInt8.min...UInt8.max {
            let scalar = HKDF<SHA256>.deriveKey(
                inputKeyMaterial: SymmetricKey(data: ticket), salt: PushContext.pairPush, info: Data([counter]),
                outputByteCount: 32)
            if let key = scalar.withUnsafeBytes({ try? P256.Signing.PrivateKey(rawRepresentation: Data($0)) }) {
                return key
            }
        }
        preconditionFailure("256 tries without a valid scalar")
    }
}

// MARK: - Size budgets

/// The budgets a push request must fit (docs/spec/04-transport.md#requests): the request body
/// the gateway takes, and the APNs payload it builds from it.
public enum PushBudget {
    public static let maxRequest = 8 * 1024
    public static let maxPayload = 4096

    /// The APNs payload the gateway builds for a `sealed` push to an app of `app` (the
    /// binding's), as `gateway/src/payloads.ts` builds it.
    static func sealedPayload(app: String, urgent: Bool, from: String, sealed: String) -> JSONText {
        let denrei = JSONText.object([("v", .int(1)), ("f", .string(from)), ("s", .string(sealed))])
        let aps: JSONText
        if !urgent {
            aps = .object([("content-available", .int(1))])
        } else if app == "mac" {
            aps = .object([
                ("alert", .object([("title", .string("denrei")), ("body", .string("A device is connecting"))])),
                ("content-available", .int(1)),
            ])
        } else {
            aps = .object([
                ("alert", .object([
                    ("title", .string("denrei")), ("loc-key", .string("Your Mac answered")),
                ])),
                ("content-available", .int(1)),
                ("mutable-content", .int(1)),
            ])
        }
        return .object([("aps", aps), ("denrei", denrei)])
    }

    /// Whether a `sealed` push fits both budgets.
    public static func fits(_ body: PushBody, app: String, urgent: Bool, from: String, sealed: String) -> Bool {
        sealedPayload(app: app, urgent: urgent, from: from, sealed: sealed).serialized.utf8.count <= maxPayload
            && body.jsonData.count <= maxRequest
    }
}

// MARK: - JSON text

/// A JSON value written compactly, with object keys in the order given (as `serde_json`
/// writes the Rust structs), so the bodies signed here read like the daemon's.
indirect enum JSONText: Sendable {
    case string(String)
    case int(Int64)
    case uint(UInt64)
    case bool(Bool)
    case object([(String, JSONText)])
    case array([JSONText])
    /// Any value; its object keys are written sorted.
    case value(JSONValue)

    var serialized: String {
        var out = ""
        write(to: &out)
        return out
    }

    func write(to out: inout String) {
        switch self {
        case .string(let s): Self.quote(s, into: &out)
        case .int(let n): out += String(n)
        case .uint(let n): out += String(n)
        case .bool(let b): out += b ? "true" : "false"
        case .object(let fields):
            out += "{"
            for (i, (key, value)) in fields.enumerated() {
                if i > 0 { out += "," }
                Self.quote(key, into: &out)
                out += ":"
                value.write(to: &out)
            }
            out += "}"
        case .array(let items):
            out += "["
            for (i, item) in items.enumerated() {
                if i > 0 { out += "," }
                item.write(to: &out)
            }
            out += "]"
        case .value(let v):
            switch v {
            case .null: out += "null"
            case .bool(let b): JSONText.bool(b).write(to: &out)
            case .integer(let n): JSONText.int(n).write(to: &out)
            case .number(let d): out += d.isFinite ? "\(d)" : "null"
            case .string(let s): JSONText.string(s).write(to: &out)
            case .array(let items): JSONText.array(items.map { .value($0) }).write(to: &out)
            case .object(let o): JSONText.object(o.keys.sorted().map { ($0, .value(o[$0]!)) }).write(to: &out)
            }
        }
    }

    private static func quote(_ s: String, into out: inout String) {
        out += "\""
        for scalar in s.unicodeScalars {
            switch scalar {
            case "\"": out += "\\\""
            case "\\": out += "\\\\"
            case "\n": out += "\\n"
            case "\r": out += "\\r"
            case "\t": out += "\\t"
            case "\u{08}": out += "\\b"
            case "\u{0C}": out += "\\f"
            case _ where scalar.value < 0x20:
                out += "\\u00" + String(format: "%02x", scalar.value)
            default:
                out.unicodeScalars.append(scalar)
            }
        }
        out += "\""
    }
}

/// Bindings the gateway issues under the app's own `ios` binding, for its Live Activity
/// tokens (docs/spec/04-transport.md#bindings).
public enum ChildBinding {
    /// For one activity's update token.
    public static let activity = "ios-liveactivity"
    /// For the push-to-start token.
    public static let start = "ios-start"

    /// Whether `binding` is one of `token` for `app` under `parent`: the parent's owner,
    /// environment and topic, expiring no later than the parent.
    public static func fits(_ binding: Signed, app: String, token: String, parent: Signed) -> Bool {
        guard let b = try? binding.decode(BindingBody.self), let p = try? parent.decode(BindingBody.self) else {
            return false
        }
        return b.app == app && b.token == token && b.owner == p.owner && b.env == p.env && b.topic == p.topic
            && b.expires <= p.expires && b.issued <= b.expires
    }
}
