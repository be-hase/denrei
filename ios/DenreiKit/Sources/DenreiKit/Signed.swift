import CryptoKit
import Foundation

/// The current time in Unix seconds.
public func unixNow(_ date: Date = .now) -> UInt64 {
    UInt64(max(0, date.timeIntervalSince1970.rounded(.down)))
}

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
}
