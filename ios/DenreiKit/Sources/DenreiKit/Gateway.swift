import Foundation

/// Why a request to the push gateway failed.
public enum GatewayError: Error, Equatable, Sendable, CustomStringConvertible {
    /// The gateway URL isn't `https` (or `http` to this machine), or has credentials, a
    /// query or a fragment.
    case badURL
    /// `410`: APNs no longer accepts the token. The sender stops using the address it used.
    case unregistered
    /// `429`: the recipient's limit is reached; wait this many seconds.
    case rateLimited(retryAfter: UInt64)
    /// `413`, or the request doesn't fit the budget before sending.
    case tooLarge
    /// Any other error status, with the gateway's short reason.
    case refused(status: Int, message: String)
    case network(String)
    /// The answer isn't what the gateway sends.
    case malformed

    public var description: String {
        switch self {
        case .badURL: "the gateway URL must be https, without credentials, query or fragment"
        case .unregistered: "the recipient's push token is no longer valid"
        case .rateLimited(let after): "rate limited for \(after) s"
        case .tooLarge: "too large for a push"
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

/// The client of the push gateway (docs/spec/04-transport.md#push-gateway): bindings and
/// pushes. Requests are small and short-lived: short timeouts, no redirects, and answers
/// read up to a small limit.
public struct GatewayClient: Sendable {
    /// Sends one request; replaceable in tests.
    public typealias Send = @Sendable (URLRequest) async throws -> (Data, HTTPURLResponse)

    public let base: URL
    /// How long one request may take, in seconds.
    public let timeout: TimeInterval
    private let send: Send

    static let maxAnswer = 64 * 1024
    /// Waited after a `429` without a usable `Retry-After`.
    static let defaultRetryAfter: UInt64 = 60

    /// `timeout` bounds each request: short ones for work in the background, where the
    /// app has about 30 seconds in all.
    public init(base text: String, timeout: TimeInterval = 15, send: Send? = nil) throws(GatewayError) {
        base = try Self.check(text)
        self.timeout = timeout
        self.send = send ?? Self.urlSession
    }

    /// Checks a gateway URL: `https`, or `http` to this machine only (for tests and local
    /// development). No credentials, query or fragment. Returns it without a trailing slash.
    static func check(_ text: String) throws(GatewayError) -> URL {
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

    // MARK: Bindings

    /// The renewal part of a bind request: the current binding, signed by its owner.
    public struct Renewal: Sendable {
        public let binding: Signed
        public let t: UInt64
        public let sig: String
    }

    /// Signs a renewal of `binding` at `t`.
    public static func renewal(of binding: Signed, t: UInt64, signer: some MessageSigner) throws(DenreiError) -> Renewal {
        let sig = try signer.signature(over: try PushBytes.renewMessage(bindingSig: binding.sig, t: t))
        return Renewal(binding: binding, t: t, sig: Base64URL.encode(sig))
    }

    /// `POST /v1/bind`: asks for a challenge push to `token`.
    public func bind(token: String, app: String, owner: String, renew: Renewal? = nil) async throws(GatewayError) {
        var fields: [(String, JSONText)] = [("token", .string(token)), ("app", .string(app)), ("owner", .string(owner))]
        if let renew {
            fields.append(("renew", .object([
                ("binding", renew.binding.json), ("t", .uint(renew.t)), ("sig", .string(renew.sig)),
            ])))
        }
        _ = try await post("/v1/bind", Data(JSONText.object(fields).serialized.utf8))
    }

    /// `POST /v1/bind/confirm`: answers the challenge `c` (32 bytes) of time `t` with the
    /// owner's signature, and returns the binding.
    public func confirm(
        token: String, app: String, owner: some MessageSigner, t: UInt64, c: Data
    ) async throws(GatewayError) -> Signed {
        let sig: Data
        do { sig = try owner.signature(over: PushBytes.confirmMessage(c)) } catch { throw .malformed }
        let body = JSONText.object([
            ("token", .string(token)), ("app", .string(app)), ("owner", .string(Base64URL.encode(owner.publicKey.sec1))),
            ("t", .uint(t)), ("c", .string(Base64URL.encode(c))), ("sig", .string(Base64URL.encode(sig))),
        ])
        let answer = try await post("/v1/bind/confirm", Data(body.serialized.utf8))
        guard let binding = try? JSONDecoder().decode(BindAnswer.self, from: answer).binding else { throw .malformed }
        return binding
    }

    private struct BindAnswer: Decodable { let binding: Signed }

    /// `POST /v1/bind/child`: a binding of `token` (a Live Activity token: `app`
    /// `ios-liveactivity` or `ios-start`) under `parent`, the app's own binding, signed at `t`
    /// by its owner. Checked against the request before it is returned.
    public func bindChild(
        token: String, app: String, parent: Signed, owner: some MessageSigner, t: UInt64
    ) async throws(GatewayError) -> Signed {
        let sig: Data
        do {
            sig = try owner.signature(over: try PushBytes.childMessage(parentSig: parent.sig, app: app, token: token, t: t))
        } catch { throw .malformed }
        let body = JSONText.object([
            ("token", .string(token)), ("app", .string(app)), ("parent", parent.json), ("t", .uint(t)),
            ("sig", .string(Base64URL.encode(sig))),
        ])
        let answer = try await post("/v1/bind/child", Data(body.serialized.utf8))
        guard let binding = try? JSONDecoder().decode(BindAnswer.self, from: answer).binding,
              ChildBinding.fits(binding, app: app, token: token, parent: parent)
        else { throw .malformed }
        return binding
    }

    // MARK: Pushes

    /// `POST /v1/push`. The body must fit the budgets (`PushBudget`); one over the request
    /// budget isn't sent.
    public func push(_ body: PushBody) async throws(GatewayError) {
        let data = body.jsonData
        guard data.count <= PushBudget.maxRequest else { throw .tooLarge }
        _ = try await post("/v1/push", data)
    }

    // MARK: Sending

    private func post(_ path: String, _ body: Data) async throws(GatewayError) -> Data {
        var request = URLRequest(url: base.appending(path: path), timeoutInterval: timeout)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = body
        let (data, response): (Data, HTTPURLResponse)
        do {
            (data, response) = try await send(request)
        } catch let error as GatewayError {
            throw error
        } catch let error as URLError {
            throw .network(error.code == .timedOut ? "timed out" : "request failed (\(error.code.rawValue))")
        } catch {
            throw .network("request failed")
        }
        guard data.count <= Self.maxAnswer else { throw .malformed }
        let status = response.statusCode
        if (200..<300).contains(status) { return data }
        switch status {
        case 410: throw .unregistered
        case 413: throw .tooLarge
        case 429:
            let after = response.value(forHTTPHeaderField: "Retry-After")
                .flatMap { UInt64($0.trimmingCharacters(in: .whitespaces)) }
            throw .rateLimited(retryAfter: min(after ?? Self.defaultRetryAfter, 24 * 3600))
        default:
            struct Refusal: Decodable { let error: String? }
            let message = (try? JSONDecoder().decode(Refusal.self, from: data))?.error ?? ""
            throw .refused(status: status, message: String(message.prefix(200)))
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
        config.timeoutIntervalForRequest = 15
        config.timeoutIntervalForResource = 30
        config.httpShouldSetCookies = false
        config.urlCache = nil
        return URLSession(configuration: config)
    }()

    private static let urlSession: Send = { request in
        let (data, response) = try await session.data(for: request, delegate: NoRedirects())
        guard let http = response as? HTTPURLResponse else { throw GatewayError.malformed }
        return (data, http)
    }
}
