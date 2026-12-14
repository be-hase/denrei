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

    static func write(_ account: String, _ data: Data) throws {
        SecItemDelete(query(account) as CFDictionary)
        var q = query(account)
        q[kSecValueData as String] = data
        q[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        let status = SecItemAdd(q as CFDictionary, nil)
        guard status == errSecSuccess else { throw Failure(status: status) }
    }
}
