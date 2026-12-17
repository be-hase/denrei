import CryptoKit
import Foundation

/// A host or device id: the first 16 bytes of SHA-256 over the compressed SEC1 signing key.
/// Its text form is lowercase base32 without padding (26 characters).
public struct KeyID: Hashable, Sendable, CustomStringConvertible {
    public let bytes: Data

    public init(publicKey: P256.Signing.PublicKey) {
        bytes = Data(SHA256.hash(data: publicKey.compressedRepresentation).prefix(16))
    }

    public init(bytes: some DataProtocol) throws(DenreiError) {
        guard bytes.count == 16 else { throw .encoding("id") }
        self.bytes = Data(bytes)
    }

    public init(text: String) throws(DenreiError) {
        guard let bytes = Base32.decode(text), bytes.count == 16 else { throw .encoding("id") }
        self.bytes = bytes
    }

    public var text: String { Base32.encode(bytes) }
    public var description: String { text }
}

/// Anything that signs with a P-256 key: a software key, or a Secure Enclave key on the device.
public protocol MessageSigner: Sendable {
    var publicKey: P256.Signing.PublicKey { get }
    /// ECDSA P-256 with SHA-256 over `message`, as raw `r || s` (64 bytes).
    func sign(_ message: Data) throws -> Data
}

extension P256.Signing.PrivateKey: MessageSigner {
    public func sign(_ message: Data) throws -> Data {
        try signature(for: message).rawRepresentation
    }
}

extension SecureEnclave.P256.Signing.PrivateKey: MessageSigner {
    public func sign(_ message: Data) throws -> Data {
        try signature(for: message).rawRepresentation
    }
}

extension MessageSigner {
    var id: KeyID { KeyID(publicKey: publicKey) }

    func signature(over message: Data) throws(DenreiError) -> Data {
        do { return try sign(message) } catch { throw .crypto }
    }
}

extension P256.Signing.PublicKey {
    /// Parses an uncompressed SEC1 public key (65 bytes, `04 || x || y`), the only encoding
    /// on the wire: compressed and hybrid ones, and points not on the curve, are refused
    /// (docs/spec/06-security.md#keys).
    public init(sec1 bytes: some DataProtocol) throws(DenreiError) {
        let bytes = Data(bytes)
        guard bytes.count == 65, bytes.first == 0x04 else { throw .encoding("public key") }
        do { try self.init(x963Representation: bytes) } catch { throw .encoding("public key") }
    }

    /// Uncompressed SEC1 (65 bytes), the form used on the wire.
    public var sec1: Data { x963Representation }

    /// Verifies a raw `r || s` ECDSA P-256/SHA-256 signature over `message`.
    public func verify(_ signature: some DataProtocol, over message: some DataProtocol) throws(DenreiError) {
        guard let sig = try? P256.Signing.ECDSASignature(rawRepresentation: signature),
              isValidSignature(sig, for: message)
        else { throw .badSignature }
    }
}

extension P256.KeyAgreement.PublicKey {
    /// Parses an uncompressed SEC1 public key (65 bytes, `04 || x || y`), the only encoding
    /// on the wire: compressed and hybrid ones, and points not on the curve, are refused
    /// (docs/spec/06-security.md#keys).
    public init(sec1 bytes: some DataProtocol) throws(DenreiError) {
        let bytes = Data(bytes)
        guard bytes.count == 65, bytes.first == 0x04 else { throw .encoding("public key") }
        do { try self.init(x963Representation: bytes) } catch { throw .encoding("public key") }
    }
}

func sha256(_ parts: Data...) -> Data {
    var h = SHA256()
    for p in parts { h.update(data: p) }
    return Data(h.finalize())
}
