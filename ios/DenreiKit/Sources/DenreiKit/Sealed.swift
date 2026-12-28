import CryptoKit
import Foundation

/// What a notification says, sealed to this device (docs/spec/06-security.md#sealed-messages).
///
/// HPKE base mode (RFC 9180) with DHKEM(P-256, HKDF-SHA256), HKDF-SHA256 and AES-256-GCM.
///
///     sealed    = enc(65) || HPKE ciphertext
///     plaintext = len(u32 BE) || payload || ECDSA signature(64) over info || payload
///     info      = "denrei-notify/1" || host_id || device_id    (signed by the host)
public enum Sealed {
    static let suite = HPKE.Ciphersuite(kem: .P256_HKDF_SHA256, kdf: .HKDF_SHA256, aead: .AES_GCM_256)
    static let encLength = 65

    public static func info(hostID: KeyID, deviceID: KeyID) -> Data {
        Data("denrei-notify/1".utf8) + hostID.bytes + deviceID.bytes
    }

    /// Signs `payload` and seals it to the recipient's key, as the host does.
    public static func seal(
        hostID: KeyID, deviceID: KeyID, signer: some MessageSigner,
        recipient: P256.KeyAgreement.PublicKey, payload: Data
    ) throws(DenreiError) -> Data {
        guard let len = UInt32(exactly: payload.count) else { throw .tooLarge }
        let info = info(hostID: hostID, deviceID: deviceID)
        let sig = try signer.signature(over: info + payload)
        let plaintext = withUnsafeBytes(of: len.bigEndian) { Data($0) } + payload + sig
        do {
            var sender = try HPKE.Sender(recipientKey: recipient, ciphersuite: suite, info: info)
            return try sender.encapsulatedKey + sender.seal(plaintext)
        } catch {
            throw .crypto
        }
    }

    /// Opens a sealed payload and checks the sender's signature. The sender must be the
    /// host whose id is in `info`.
    public static func open(
        hostID: KeyID, deviceID: KeyID, sender: P256.Signing.PublicKey,
        recipient: P256.KeyAgreement.PrivateKey, sealed: Data
    ) throws(DenreiError) -> Data {
        guard KeyID(publicKey: sender) == hostID else { throw .badSignature }
        let sealed = [UInt8](sealed)
        guard sealed.count >= encLength + 16 else { throw .malformed("sealed") }
        // `enc` is an uncompressed point, like every public key on the wire.
        guard sealed[0] == 0x04 else { throw .malformed("enc") }
        let info = info(hostID: hostID, deviceID: deviceID)
        guard var receiver = try? HPKE.Recipient(
            privateKey: recipient, ciphersuite: suite, info: info, encapsulatedKey: Data(sealed[..<encLength]))
        else { throw .malformed("enc") }
        guard let pt = try? [UInt8](receiver.open(sealed[encLength...])) else { throw .crypto }
        guard pt.count >= 4 + 64 else { throw .malformed("sealed plaintext") }
        let len = pt[..<4].reduce(0) { $0 << 8 | Int($1) }
        guard len == pt.count - 4 - 64 else { throw .malformed("sealed plaintext") }
        let payload = Data(pt[4..<(pt.count - 64)])
        try sender.verify(pt[(pt.count - 64)...], over: info + payload)
        return payload
    }
}
