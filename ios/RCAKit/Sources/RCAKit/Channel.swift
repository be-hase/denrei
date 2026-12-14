import CryptoKit
import Foundation

// Record layer (docs/spec/05-protocol.md#records).
//
//   RECORD  04 | seq(u64 BE) | ack(u64 BE) | AES-256-GCM ciphertext and tag
//   nonce = 00000000 || seq, aad = "rca/1" || channel_id || seq || ack

/// Keys derived from a handshake: `PRK = HKDF-Extract(salt = TH3, ikm = ECDH(eD, eH))`, then
/// expanded with the "rca/1 ..." labels.
public struct ChannelKeys: Sendable {
    public let d2h: SymmetricKey
    public let h2d: SymmetricKey
    public let channelID: Data
    public let resume: Data

    public init(shared: Data, th3: Data) {
        let prk = HKDF<SHA256>.extract(inputKeyMaterial: SymmetricKey(data: shared), salt: th3)
        func expand(_ label: String, _ count: Int) -> SymmetricKey {
            HKDF<SHA256>.expand(pseudoRandomKey: prk, info: Data(label.utf8), outputByteCount: count)
        }
        d2h = expand("rca/1 d2h", 32)
        h2d = expand("rca/1 h2d", 32)
        channelID = expand("rca/1 channel id", 16).withUnsafeBytes { Data($0) }
        resume = expand("rca/1 resume", 32).withUnsafeBytes { Data($0) }
    }
}

/// An established channel: keys and record sequence numbers.
///
/// A reference type on purpose: copying the sequence state would reuse nonces. Only a
/// handshake's consuming `finish` creates one, so each set of keys has exactly one channel.
public final class Channel {
    public enum Role: Sendable { case device, host }

    public static let typeRecord: UInt8 = 0x04
    /// Largest plaintext of one record.
    public static let maxPlaintext = 256 * 1024
    /// Records per direction before the channel must be replaced by a new handshake.
    public static let maxRecords: UInt64 = 1 << 32
    /// Plaintext bytes per direction under one key (2^32 AES blocks).
    public static let maxKeyBytes: UInt64 = 1 << 36

    static let headerLength = 17
    static let tagLength = 16

    public let role: Role
    public let channelID: Data
    /// Transcript hash, for the pairing fingerprint and proof of possession.
    public let th3: Data
    /// Secret for channel resumption (kept in memory only).
    public let resume: Data

    private let sendKey: SymmetricKey
    private let recvKey: SymmetricKey
    var sendSeq: UInt64 = 0
    var sentBytes: UInt64 = 0
    var recvNext: UInt64 = 0
    var recvBytes: UInt64 = 0
    /// Records the peer has acknowledged: the next seq it expects from us.
    public private(set) var peerAck: UInt64 = 0

    init(role: Role, shared: Data, th3: Data) {
        let keys = ChannelKeys(shared: shared, th3: th3)
        self.role = role
        self.th3 = th3
        channelID = keys.channelID
        resume = keys.resume
        (sendKey, recvKey) = role == .device ? (keys.d2h, keys.h2d) : (keys.h2d, keys.d2h)
    }

    /// The six words both sides show during pairing.
    public var fingerprint: [String] { Fingerprint.words(th3: th3) }

    private static func nonce(_ seq: UInt64) -> AES.GCM.Nonce {
        try! AES.GCM.Nonce(data: Data(count: 4) + seq.bigEndianBytes)
    }

    private func aad(seq: UInt64, ack: UInt64) -> Data {
        Data("rca/1".utf8) + channelID + seq.bigEndianBytes + ack.bigEndianBytes
    }

    /// Encrypts one application message into a record. An empty plaintext carries only the ack.
    public func seal(_ plaintext: Data) throws(RCAError) -> Data {
        guard plaintext.count <= Self.maxPlaintext else { throw .tooLarge }
        guard sendSeq < Self.maxRecords, sentBytes + UInt64(plaintext.count) <= Self.maxKeyBytes else {
            throw .exhausted
        }
        let (seq, ack) = (sendSeq, recvNext)
        guard let box = try? AES.GCM.seal(
            plaintext, using: sendKey, nonce: Self.nonce(seq), authenticating: aad(seq: seq, ack: ack))
        else { throw .crypto }
        sendSeq += 1
        sentBytes += UInt64(plaintext.count)
        return Data([Self.typeRecord]) + seq.bigEndianBytes + ack.bigEndianBytes + box.ciphertext + box.tag
    }

    /// Decrypts a record. Returns `nil` for a duplicate (already received).
    ///
    /// Only records are accepted: a cleartext abort is a handshake message, and on an
    /// established channel anyone on the path could forge one.
    public func open(_ record: Data) throws(RCAError) -> Data? {
        let record = [UInt8](record)
        guard record.count >= Self.headerLength + Self.tagLength, record[0] == Self.typeRecord else {
            throw .malformed("record")
        }
        guard record.count <= Self.headerLength + Self.maxPlaintext + Self.tagLength else { throw .tooLarge }
        let seq = UInt64(bigEndianBytes: record[1..<9])
        let ack = UInt64(bigEndianBytes: record[9..<17])
        if seq < recvNext { return nil }
        guard seq == recvNext else { throw .outOfOrder }
        guard recvNext < Self.maxRecords else { throw .exhausted }
        let tagStart = record.count - Self.tagLength
        guard let box = try? AES.GCM.SealedBox(
                nonce: Self.nonce(seq), ciphertext: record[Self.headerLength..<tagStart], tag: record[tagStart...]),
              let plaintext = try? AES.GCM.open(box, using: recvKey, authenticating: aad(seq: seq, ack: ack))
        else { throw .crypto }
        // `ack` is the next seq the peer expects from us: it can't exceed what we sent.
        guard ack <= sendSeq else { throw .malformed("ack") }
        // The peer's key carries at most `maxKeyBytes` too: a sender past it is misbehaving.
        guard recvBytes + UInt64(plaintext.count) <= Self.maxKeyBytes else { throw .exhausted }
        recvBytes += UInt64(plaintext.count)
        recvNext += 1
        peerAck = max(peerAck, ack)
        return plaintext
    }
}

extension UInt64 {
    var bigEndianBytes: Data { withUnsafeBytes(of: bigEndian) { Data($0) } }

    init(bigEndianBytes bytes: ArraySlice<UInt8>) {
        self = bytes.reduce(0) { $0 << 8 | UInt64($1) }
    }
}
