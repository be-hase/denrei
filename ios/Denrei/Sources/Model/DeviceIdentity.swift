import CryptoKit
import DenreiKit
import Foundation
import Security

/// This device's keys: the signing key in the Secure Enclave (a software key where there is
/// none, such as the simulator) and the box key in the Keychain, both in the access group
/// shared with the extensions. Created on first use.
enum DeviceIdentity {
    private static let signTag = "device.sign"
    private static let boxTag = DeviceBox.account

    static func load() throws -> DeviceKeys {
        let signer: any MessageSigner
        if SecureEnclave.isAvailable {
            if let data = try Keychain.read(signTag) {
                signer = try SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: data)
            } else {
                let key = try SecureEnclave.P256.Signing.PrivateKey()
                try Keychain.write(signTag, key.dataRepresentation)
                signer = key
            }
        } else if let data = try Keychain.read(signTag) {
            signer = try P256.Signing.PrivateKey(rawRepresentation: data)
        } else {
            let key = P256.Signing.PrivateKey()
            try Keychain.write(signTag, key.rawRepresentation)
            signer = key
        }
        let box: P256.KeyAgreement.PrivateKey
        if let data = try Keychain.read(boxTag) {
            box = try P256.KeyAgreement.PrivateKey(rawRepresentation: data)
        } else {
            box = P256.KeyAgreement.PrivateKey()
            try Keychain.write(boxTag, box.rawRepresentation)
        }
        return DeviceKeys(signer: signer, boxKey: box.publicKey)
    }

    /// The box private key, which opens the pushes hosts seal to this device. `nil` before
    /// `load()` has created it.
    static func boxKey() throws -> P256.KeyAgreement.PrivateKey? {
        try DeviceBox.load()
    }
}
