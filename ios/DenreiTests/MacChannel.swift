import CryptoKit
import DenreiKit
import Foundation

// The Mac's side of denrei/1, as far as the tests' daemon needs it: the handshake with a paired
// device, and records on the one connection (docs/spec/06-security.md#channel-handshake,
// docs/spec/05-protocol.md#records). The device's side is the core's.

struct NotDenrei: Error {}

/// The Mac's answer to a device's first message.
nonisolated struct MacHandshake {
    private let th3: Data
    private let shared: SharedSecret
    /// The message to send.
    let m2: Data

    /// Answers M1: `01 | version | mode | device_id(16) | eD(65) | nD(32)`.
    init(hostKey: P256.Signing.PrivateKey, m1: Data) throws {
        let m1 = Data(m1)
        guard m1.count == 116, m1[0] == 1, m1[1] == 1, m1[2] == 0 else { throw NotDenrei() }
        let own = P256.KeyAgreement.PrivateKey()
        let eH = own.publicKey.x963Representation
        let nH = Data((0..<32).map { _ in UInt8.random(in: .min ... .max) })
        var transcript = Data("denrei-hs/1".utf8)
        for part in [m1[2..<3], KeyID(publicKey: hostKey.publicKey).bytes, m1[3...], eH, nH] { transcript += part }
        let th2 = Data(SHA256.hash(data: transcript))
        // The transcript takes the signature with the lower `s`: this makes one that has it.
        var signature = try hostKey.signature(for: th2).rawRepresentation
        while signature[32] >= 0x7f { signature = try hostKey.signature(for: th2).rawRepresentation }
        th3 = Data(SHA256.hash(data: th2 + signature))
        shared = try own.sharedSecretFromKeyAgreement(with: P256.KeyAgreement.PublicKey(x963Representation: m1[19..<84]))
        m2 = Data([2]) + eH + nH + signature
    }

    /// Checks M3, `03 | signature(64)`: the channel with the device whose key is `device`.
    func finish(m3: Data, device: P256.Signing.PublicKey) throws -> MacChannel {
        guard m3.first == 3,
              device.isValidSignature(try .init(rawRepresentation: m3.dropFirst()), for: th3) else { throw NotDenrei() }
        return MacChannel(shared: shared, th3: th3)
    }
}

/// The records of one connection: `04 | seq(u64) | ack(u64) | ciphertext and tag`.
nonisolated final class MacChannel {
    private let toDevice, fromDevice: SymmetricKey
    private let id: Data
    private var sent: UInt64 = 0
    private var received: UInt64 = 0

    fileprivate init(shared: SharedSecret, th3: Data) {
        let secret = shared.withUnsafeBytes { SymmetricKey(data: $0) }
        let prk = HKDF<SHA256>.extract(inputKeyMaterial: secret, salt: th3)
        func key(_ label: String, _ count: Int) -> SymmetricKey {
            HKDF<SHA256>.expand(pseudoRandomKey: prk, info: Data("denrei/1 \(label)".utf8), outputByteCount: count)
        }
        toDevice = key("h2d", 32)
        fromDevice = key("d2h", 32)
        id = key("channel id", 16).withUnsafeBytes { Data($0) }
    }

    private func nonce(_ seq: UInt64) throws -> AES.GCM.Nonce { try .init(data: Data(count: 4) + Self.bytes(seq)) }
    private func bound(_ numbers: Data) -> Data { Data("denrei/1".utf8) + id + numbers }
    private static func bytes(_ n: UInt64) -> Data { withUnsafeBytes(of: n.bigEndian) { Data($0) } }

    func seal(_ message: Data) throws -> Data {
        let numbers = Self.bytes(sent) + Self.bytes(received)
        let box = try AES.GCM.seal(message, using: toDevice, nonce: nonce(sent), authenticating: bound(numbers))
        sent += 1
        return Data([4]) + numbers + box.ciphertext + box.tag
    }

    /// The next record's message, empty for one that only acknowledges.
    func open(_ record: Data) throws -> Data {
        let record = Data(record)
        guard record.count >= 33, record[0] == 4, record[1..<9] == Self.bytes(received) else { throw NotDenrei() }
        let box = try AES.GCM.SealedBox(
            nonce: nonce(received), ciphertext: record[17..<(record.count - 16)], tag: record.suffix(16))
        let message = try AES.GCM.open(box, using: fromDevice, authenticating: bound(record[1..<17]))
        received += 1
        return message
    }
}
