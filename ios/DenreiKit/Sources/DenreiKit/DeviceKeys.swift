import CryptoKit
import Foundation

/// The device's keys, as the client uses them. The signing key may live in the Secure
/// Enclave and the box key in the Keychain.
public struct DeviceKeys: Sendable {
    public let signer: any MessageSigner
    /// The key that opens what the host seals to this device: the relay's replies.
    public let box: P256.KeyAgreement.PrivateKey

    public init(signer: any MessageSigner, box: P256.KeyAgreement.PrivateKey) {
        self.signer = signer
        self.box = box
    }

    /// The public key the host seals its replies to.
    public var boxKey: P256.KeyAgreement.PublicKey { box.publicKey }

    public var id: KeyID { KeyID(publicKey: signer.publicKey) }
}

/// Device keys held in memory, for tools and tests. Codable as base64url raw private keys,
/// so whoever stores them must keep the result secret.
public struct SoftwareDeviceKeys: Codable, Sendable {
    public let signing: P256.Signing.PrivateKey
    public let box: P256.KeyAgreement.PrivateKey

    public init(signing: P256.Signing.PrivateKey = .init(), box: P256.KeyAgreement.PrivateKey = .init()) {
        self.signing = signing
        self.box = box
    }

    public var deviceKeys: DeviceKeys { DeviceKeys(signer: signing, box: box) }

    private enum CodingKeys: String, CodingKey {
        case signing = "sign_secret"
        case box = "box_secret"
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        signing = try .init(rawRepresentation: Base64URL.decode(c.decode(String.self, forKey: .signing)))
        box = try .init(rawRepresentation: Base64URL.decode(c.decode(String.self, forKey: .box)))
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(Base64URL.encode(signing.rawRepresentation), forKey: .signing)
        try c.encode(Base64URL.encode(box.rawRepresentation), forKey: .box)
    }
}
