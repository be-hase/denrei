import CryptoKit
import Foundation
import RCAKit
import Security

/// This device's keys: the signing key in the Secure Enclave (a software key where there is
/// none, such as the simulator) and the box key in the Keychain. Created on first use.
enum DeviceIdentity {
    private static let signTag = "device.sign"
    private static let boxTag = "device.box"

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
        try Keychain.read(boxTag).map { try P256.KeyAgreement.PrivateKey(rawRepresentation: $0) }
    }
}

/// Generic-password items, readable after the first unlock, never leaving this device (not
/// synced, and not restored onto another device from a backup).
enum Keychain {
    struct Failure: Error, CustomStringConvertible {
        var status: OSStatus
        var description: String { "Keychain error \(status)" }
    }

    private static func query(_ account: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "rca",
            kSecAttrAccount as String: account,
        ]
    }

    static func read(_ account: String) throws -> Data? {
        var q = query(account)
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: CFTypeRef?
        let status = SecItemCopyMatching(q as CFDictionary, &out)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess else { throw Failure(status: status) }
        return out as? Data
    }

    static func delete(_ account: String) {
        SecItemDelete(query(account) as CFDictionary)
    }

    /// Stores `data`, replacing the item in place, so there is no moment without one. An item
    /// that already holds `data` is left alone.
    static func write(_ account: String, _ data: Data) throws {
        if try read(account) == data { return }
        let attributes: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        var status = SecItemUpdate(query(account) as CFDictionary, attributes as CFDictionary)
        if status == errSecItemNotFound {
            let q = query(account).merging(attributes) { _, new in new }
            status = SecItemAdd(q as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw Failure(status: status) }
    }
}
