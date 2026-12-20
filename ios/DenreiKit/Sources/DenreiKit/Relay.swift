import CryptoKit
import Foundation

// The relay (docs/spec/04-transport.md#relay): the device reaches its Mac through the gateway
// with a grant the Mac signed. Each relay request carries a message sealed to the Mac and
// gets the Mac's sealed reply, or none, in the gateway's answer.

/// The context strings that signatures over relay objects start with.
public enum RelayContext {
    public static let grant = Data("denrei-relay-grant/1".utf8)
    public static let request = Data("denrei-relay-request/1".utf8)
    static let pairRelay = Data("denrei-pair-relay/1".utf8)
}

/// The current time in Unix seconds.
public func unixNow(_ date: Date = .now) -> UInt64 {
    UInt64(max(0, date.timeIntervalSince1970.rounded(.down)))
}

/// A random 16-byte id, base64url: of a signaling message or a relay request.
public func randomMessageID() -> String {
    Base64URL.encode((0..<16).map { _ in UInt8.random(in: .min ... .max) })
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

    /// The `body.sig` form a pairing link carries (`g`).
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

// MARK: - Grants

/// Who a grant is for: a paired device, or a device pairing with a ticket.
public enum GrantPurpose: String, Codable, Sendable {
    case peer
    case pair
}

/// What a grant says: the host lets `sender` reach it through the relay until `expires`.
public struct GrantBody: Decodable, Sendable, Equatable {
    public let v: Int
    /// The host signing key, base64url of the SEC1 point.
    public let host: String
    /// The sender's signing key, base64url of the SEC1 point.
    public let sender: String
    public let purpose: GrantPurpose
    /// Unix time, seconds.
    public let expires: UInt64
}

/// A grant, opened with the host key it must be signed by.
public struct Grant: Sendable, Equatable {
    public let signed: Signed
    public let body: GrantBody

    /// Opens `signed`: signed by `host`, for `sender` and `purpose`.
    public init(
        _ signed: Signed, host: P256.Signing.PublicKey, sender: P256.Signing.PublicKey, purpose: GrantPurpose
    ) throws(DenreiError) {
        let body = try signed.open(GrantBody.self, key: host, context: RelayContext.grant)
        guard body.v == 1, body.purpose == purpose, body.host == Base64URL.encode(host.sec1),
              body.sender == Base64URL.encode(sender.sec1)
        else { throw .malformed("grant") }
        self.signed = signed
        self.body = body
    }

    public var expires: UInt64 { body.expires }

    public func valid(at now: UInt64) -> Bool { now < body.expires }
}

// MARK: - Messages and keys

public enum RelayMessage {
    /// The largest `message` of a relay request, as base64url text.
    public static let maxText = 6 * 1024
    /// The largest reply taken, as base64url text.
    public static let maxReply = 8 * 1024

    /// A relay request's `message`: the sending device's id, then a sealed message from it.
    public static func text(deviceID: KeyID, sealed: Data) -> String {
        Base64URL.encode(deviceID.bytes + sealed)
    }

    /// The pairing relay key, derived from the ticket secret `T`: the sender of a pairing
    /// link's grant (docs/spec/06-security.md#pairing): `HKDF-SHA-256(salt =
    /// "denrei-pair-relay/1", ikm = T, info = counter, 32)`, with the one-byte counter
    /// counting up from 0 until the scalar is a valid private key.
    public static func pairRelayKey(ticket: Data) -> P256.Signing.PrivateKey {
        for counter in UInt8.min...UInt8.max {
            let scalar = HKDF<SHA256>.deriveKey(
                inputKeyMaterial: SymmetricKey(data: ticket), salt: RelayContext.pairRelay, info: Data([counter]),
                outputByteCount: 32)
            if let key = scalar.withUnsafeBytes({ try? P256.Signing.PrivateKey(rawRepresentation: Data($0)) }) {
                return key
            }
        }
        preconditionFailure("256 tries without a valid scalar")
    }

    /// The signed body of a relay request: `{"v":1,"id","t","grant","message"}`.
    static func request(
        message: String, grant: Signed, signer: some MessageSigner, id: String = randomMessageID(), t: UInt64
    ) throws(DenreiError) -> Signed {
        let body = JSONText.object([
            ("v", .uint(1)), ("id", .string(id)), ("t", .uint(t)), ("grant", .string(grant.sig)),
            ("message", .string(message)),
        ])
        return try Signed.seal(body, signer: signer, context: RelayContext.request)
    }
}

// MARK: - The client

/// Why a relay request failed.
public enum RelayError: Error, Equatable, Sendable, CustomStringConvertible {
    /// The gateway URL isn't `https` (or `http` to this machine), or has credentials, a
    /// query or a fragment.
    case badURL
    /// `503`: the Mac isn't connected to the relay (denrei for Mac isn't running, or the Mac
    /// is asleep or offline).
    case offline
    /// `504`: the Mac didn't reply in time.
    case noReply
    /// `409`: the gateway saw this request already.
    case replayed
    /// `429`: wait this many seconds.
    case rateLimited(retryAfter: UInt64)
    /// `413`, or the message is over the limit before sending.
    case tooLarge
    /// Any other error status, with the gateway's short reason.
    case refused(status: Int, message: String)
    case network(String)
    /// The answer isn't what the gateway sends.
    case malformed

    public var description: String {
        switch self {
        case .badURL: "the gateway URL must be https, without credentials, query or fragment"
        case .offline: "the Mac isn't connected to the relay"
        case .noReply: "the Mac didn't reply in time"
        case .replayed: "the gateway saw this request already"
        case .rateLimited(let after): "rate limited for \(after) s"
        case .tooLarge: "too large for the relay"
        case .refused(let status, let message): message.isEmpty ? "the gateway answered \(status)" : "the gateway answered \(status) (\(message))"
        case .network(let why): "cannot reach the gateway: \(why)"
        case .malformed: "the gateway's answer is malformed"
        }
    }

    /// Seconds to wait before the next request, when the gateway said so.
    public var retryAfter: UInt64? {
        if case .rateLimited(let after) = self { after } else { nil }
    }
}

/// The client of the relay (`POST /v1/relay`). No redirects, and answers read up to a small
/// limit.
public struct RelayClient: Sendable {
    /// Sends one request; replaceable in tests.
    public typealias Send = @Sendable (URLRequest) async throws -> (Data, HTTPURLResponse)

    public let base: URL
    /// How long one request may take, in seconds: the gateway waits up to 10 s for the Mac.
    public let timeout: TimeInterval
    private let send: Send

    static let maxAnswer = 16 * 1024

    private struct Answer: Decodable { let reply: String? }
    /// Waited after a `429` without a usable `Retry-After`.
    static let defaultRetryAfter: UInt64 = 60

    public init(base text: String, timeout: TimeInterval = 20, send: Send? = nil) throws(RelayError) {
        base = try Self.check(text)
        self.timeout = timeout
        self.send = send ?? Self.urlSession
    }

    /// Checks a gateway URL: `https`, or `http` to this machine only (for tests and local
    /// development). No credentials, query or fragment. Returns it without a trailing slash.
    static func check(_ text: String) throws(RelayError) -> URL {
        guard let parts = URLComponents(string: text.trimmingCharacters(in: .whitespaces)),
              let scheme = parts.scheme?.lowercased(), let host = parts.host, !host.isEmpty,
              parts.user == nil, parts.password == nil, parts.query == nil, parts.fragment == nil
        else { throw .badURL }
        let loopback = host == "localhost" || host == "127.0.0.1" || host == "::1" || host == "[::1]"
        guard scheme == "https" || (scheme == "http" && loopback) else { throw .badURL }
        var path = parts.percentEncodedPath
        while path.hasSuffix("/") { path.removeLast() }
        var clean = parts
        clean.percentEncodedPath = path
        guard let url = clean.url else { throw .badURL }
        return url
    }

    /// Sends `message` (`RelayMessage.text`) under `grant`, signed by `signer`, the grant's
    /// sender. Returns the Mac's reply (base64url of a sealed message), or `nil` when it sent
    /// none.
    public func send(
        _ message: String, grant: Signed, signer: some MessageSigner, now: UInt64 = unixNow()
    ) async throws(RelayError) -> String? {
        guard message.utf8.count <= RelayMessage.maxText else { throw .tooLarge }
        let request: Signed
        do { request = try RelayMessage.request(message: message, grant: grant, signer: signer, t: now) } catch {
            throw .malformed
        }
        let body = JSONText.object([("grant", grant.json), ("request", request.json)])
        let answer = try await post("/v1/relay", Data(body.serialized.utf8))
        guard let reply = try? JSONDecoder().decode(Answer.self, from: answer) else { throw .malformed }
        guard let text = reply.reply else { return nil }
        guard text.utf8.count <= RelayMessage.maxReply else { throw .malformed }
        return text
    }

    private func post(_ path: String, _ body: Data) async throws(RelayError) -> Data {
        var request = URLRequest(url: base.appending(path: path), timeoutInterval: timeout)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = body
        let (data, response): (Data, HTTPURLResponse)
        do {
            (data, response) = try await send(request)
        } catch let error as RelayError {
            throw error
        } catch let error as URLError {
            throw .network(error.code == .timedOut ? "timed out" : "request failed (\(error.code.rawValue))")
        } catch {
            throw .network("request failed")
        }
        guard data.count <= Self.maxAnswer else { throw .malformed }
        let status = response.statusCode
        if (200..<300).contains(status) { return data }
        struct Refusal: Decodable {
            let error: String?
            let retry_after: UInt64?
        }
        let refusal = try? JSONDecoder().decode(Refusal.self, from: data)
        switch status {
        case 409: throw .replayed
        case 413: throw .tooLarge
        case 429:
            let after = refusal?.retry_after
                ?? response.value(forHTTPHeaderField: "Retry-After").flatMap { UInt64($0.trimmingCharacters(in: .whitespaces)) }
            throw .rateLimited(retryAfter: min(after ?? Self.defaultRetryAfter, 3600))
        case 503: throw .offline
        case 504: throw .noReply
        default:
            throw .refused(status: status, message: String((refusal?.error ?? "").prefix(200)))
        }
    }

    /// Refuses redirects: a gateway answers directly.
    private final class NoRedirects: NSObject, URLSessionTaskDelegate, Sendable {
        func urlSession(
            _ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
            newRequest request: URLRequest
        ) async -> URLRequest? { nil }
    }

    private static let session: URLSession = {
        let config = URLSessionConfiguration.ephemeral
        config.timeoutIntervalForRequest = 20
        config.timeoutIntervalForResource = 30
        config.httpShouldSetCookies = false
        config.urlCache = nil
        return URLSession(configuration: config)
    }()

    private static let urlSession: Send = { request in
        let (data, response) = try await session.data(for: request, delegate: NoRedirects())
        guard let http = response as? HTTPURLResponse else { throw RelayError.malformed }
        return (data, http)
    }
}
