import CryptoKit
import Foundation

// Record layer (docs/spec/05-protocol.md#records).
//
//   RECORD  04 | seq(u64 BE) | ack(u64 BE) | AES-256-GCM ciphertext and tag
//   nonce = 00000000 || seq, aad = "denrei/1" || channel_id || seq || ack

/// Keys derived from a handshake: `PRK = HKDF-Extract(salt = TH3, ikm = ECDH(eD, eH))`, then
/// expanded with the "denrei/1 ..." labels.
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
        d2h = expand("denrei/1 d2h", 32)
        h2d = expand("denrei/1 h2d", 32)
        channelID = expand("denrei/1 channel id", 16).withUnsafeBytes { Data($0) }
        resume = expand("denrei/1 resume", 32).withUnsafeBytes { Data($0) }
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
    /// The records sent and not yet acknowledged, whole, come to at most this much with an
    /// application message (docs/spec/05-protocol.md#records, "Window").
    public static let window = 8 * 1024 * 1024
    /// How far ack-only records may go beyond the window.
    public static let ackAllowance = 64 * 1024

    static let headerLength = 17
    static let tagLength = 16
    /// A record's size beyond its plaintext.
    public static let overhead = headerLength + tagLength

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
    /// The records sent and not yet acknowledged, from seq `keptFrom` on, kept to be sent
    /// again byte for byte after a resumption (a record is never sealed twice).
    private var kept: [Data] = []
    private var keptHead = 0
    private var keptFrom: UInt64 = 0
    /// Their size, whole records.
    public private(set) var unackedBytes = 0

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
        Data("denrei/1".utf8) + channelID + seq.bigEndianBytes + ack.bigEndianBytes
    }

    /// The seq of the next record this side seals.
    public var nextSeq: UInt64 { sendSeq }
    /// The next seq expected from the peer (the `ack` of the next record sent): every record
    /// below it was received.
    public var nextExpected: UInt64 { recvNext }

    /// Whether an application message of `count` bytes fits the window now (and `seal`
    /// takes it).
    public func fits(_ count: Int) -> Bool {
        count <= Self.maxPlaintext && unackedBytes + count + Self.overhead <= Self.window
    }

    /// Encrypts one application message into a record, or an empty one into an ack-only
    /// record. An application message must fit the window (`fits`); ack-only records may go
    /// `ackAllowance` beyond it, and throw `.stalled` after that. The record is kept until
    /// the peer acknowledges it.
    public func seal(_ plaintext: Data) throws(DenreiError) -> Data {
        guard plaintext.count <= Self.maxPlaintext else { throw .tooLarge }
        let limit = plaintext.isEmpty ? Self.window + Self.ackAllowance : Self.window
        guard unackedBytes + plaintext.count + Self.overhead <= limit else { throw .stalled }
        guard sendSeq < Self.maxRecords, sentBytes + UInt64(plaintext.count) <= Self.maxKeyBytes else {
            throw .exhausted
        }
        let (seq, ack) = (sendSeq, recvNext)
        guard let box = try? AES.GCM.seal(
            plaintext, using: sendKey, nonce: Self.nonce(seq), authenticating: aad(seq: seq, ack: ack))
        else { throw .crypto }
        sendSeq += 1
        sentBytes += UInt64(plaintext.count)
        let record = Data([Self.typeRecord]) + seq.bigEndianBytes + ack.bigEndianBytes + box.ciphertext + box.tag
        kept.append(record)
        unackedBytes += record.count
        return record
    }

    /// Forgets the kept records below `next`, which the peer has.
    private func release(below next: UInt64) {
        while keptFrom < next, keptHead < kept.count {
            unackedBytes -= kept[keptHead].count
            kept[keptHead] = Data()
            keptHead += 1
            keptFrom += 1
        }
        // Compacted now and then, not on every acknowledgement.
        if keptHead > 64, keptHead * 2 > kept.count {
            kept.removeFirst(keptHead)
            keptHead = 0
        }
    }

    /// The records to send again on a resumed channel whose peer expects `next`: those
    /// still kept from `next` on, unchanged (any below it that aren't kept any more were
    /// acknowledged meanwhile). Throws `.resumePoint` when `next` is above what was sent.
    public func resend(from next: UInt64) throws(DenreiError) -> [Data] {
        guard next <= sendSeq else { throw .resumePoint }
        release(below: next)
        peerAck = max(peerAck, next)
        return Array(kept[keptHead...])
    }

    /// Decrypts a record. Returns `nil` for a duplicate (already received).
    ///
    /// Only records are accepted: a cleartext abort is a handshake message, and on an
    /// established channel anyone on the path could forge one. What can't be authenticated
    /// throws `.malformed("record")`, `.tooLarge` or `.crypto` (`isUnauthenticated`); a
    /// record after a gap throws `.outOfOrder` (the records before it were lost with a
    /// transport). Either ends only the transport (`closesTransport`): a resumption sends
    /// the missing records again. Anything else it throws is an authenticated error, which
    /// ends the channel.
    public func open(_ record: Data) throws(DenreiError) -> Data? {
        let record = [UInt8](record)
        guard record.count >= Self.headerLength + Self.tagLength, record[0] == Self.typeRecord else {
            throw .malformed("record")
        }
        guard record.count <= Self.headerLength + Self.maxPlaintext + Self.tagLength else { throw .tooLarge }
        let seq = UInt64(bigEndianBytes: record[1..<9])
        let ack = UInt64(bigEndianBytes: record[9..<17])
        if seq < recvNext { return nil }
        guard recvNext < Self.maxRecords else { throw .exhausted }
        let tagStart = record.count - Self.tagLength
        guard let box = try? AES.GCM.SealedBox(
                nonce: Self.nonce(seq), ciphertext: record[Self.headerLength..<tagStart], tag: record[tagStart...]),
              let plaintext = try? AES.GCM.open(box, using: recvKey, authenticating: aad(seq: seq, ack: ack))
        else { throw .crypto }
        // Authenticated, and not the next one: a gap. (One that doesn't decrypt is only a
        // record that can't be authenticated.)
        guard seq == recvNext else { throw .outOfOrder }
        // `ack` is the next seq the peer expects from us: it can't exceed what we sent.
        guard ack <= sendSeq else { throw .malformed("ack") }
        // The peer's key carries at most `maxKeyBytes` too: a sender past it is misbehaving.
        guard recvBytes + UInt64(plaintext.count) <= Self.maxKeyBytes else { throw .exhausted }
        recvBytes += UInt64(plaintext.count)
        recvNext += 1
        peerAck = max(peerAck, ack)
        release(below: peerAck)
        return plaintext
    }

    /// Whether an error of `open` is about a record that can't be authenticated: it closes
    /// the transport, not the channel.
    public static func isUnauthenticated(_ error: DenreiError) -> Bool {
        switch error {
        case .crypto, .tooLarge, .malformed("record"): true
        default: false
        }
    }

    /// Whether an error of `open` closes only the transport, keeping the channel to be
    /// resumed: a record that can't be authenticated, or a gap
    /// (docs/spec/05-protocol.md#records).
    public static func closesTransport(_ error: DenreiError) -> Bool {
        isUnauthenticated(error) || error == .outOfOrder
    }
}

extension UInt64 {
    var bigEndianBytes: Data { withUnsafeBytes(of: bigEndian) { Data($0) } }

    init(bigEndianBytes bytes: ArraySlice<UInt8>) {
        self = bytes.reduce(0) { $0 << 8 | UInt64($1) }
    }
}
