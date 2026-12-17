import CryptoKit
import Foundation

// Channel handshake denrei-hs/1 (docs/spec/06-security.md#channel-handshake).
//
//   M1      01 | version(1) | mode(1) | device_id(16) | eD(65) | nD(32)
//   M2      02 | eH(65) | nH(32) | sigH(64)
//   M3      03 | sigD(64)  or, when pairing, macD(32)
//   ABORT   0f | reason (UTF-8)
//
//   TH2 = SHA-256("denrei-hs/1" || mode || host_id || device_id || eD || nD || eH || nH)
//   TH3 = SHA-256(TH2 || lowS(sigH)), lowS(r || s) = r || min(s, n - s)
//   sigH = ECDSA(host, TH2), sigD = ECDSA(device, TH3), macD = HMAC-SHA-256(T, TH3)

public enum Handshake {
    public static let version: UInt8 = 1
    public static let typeM1: UInt8 = 0x01
    public static let typeM2: UInt8 = 0x02
    public static let typeM3: UInt8 = 0x03
    public static let typeAbort: UInt8 = 0x0f

    static let m1Length = 1 + 1 + 1 + 16 + 65 + 32
    static let m2Length = 1 + 65 + 32 + 64

    /// A cleartext abort, valid only while the handshake runs.
    public static func abort(reason: String) -> Data {
        Data([typeAbort]) + Data(reason.utf8)
    }

    /// The order of P-256's base point, big-endian.
    private static let order: [UInt8] = [
        0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xbc, 0xe6, 0xfa, 0xad, 0xa7, 0x17, 0x9e, 0x84, 0xf3, 0xb9, 0xca, 0xc2, 0xfc, 0x63, 0x25, 0x51,
    ]

    /// `r || min(s, n - s)` of a 64-byte `r || s` signature: either form verifies, and the
    /// transcript takes this one, so a changed `s` changes neither the keys nor the
    /// fingerprint (docs/spec/06-security.md#channel-handshake).
    static func lowS(_ signature: Data) -> Data {
        let sig = [UInt8](signature)
        guard sig.count == 64 else { return signature }
        let s = Array(sig[32...])
        // n - s, by schoolbook subtraction (s < n for a signature that verified).
        var other = [UInt8](repeating: 0, count: 32)
        var borrow = 0
        for i in stride(from: 31, through: 0, by: -1) {
            var d = Int(order[i]) - Int(s[i]) - borrow
            borrow = d < 0 ? 1 : 0
            if d < 0 { d += 256 }
            other[i] = UInt8(d)
        }
        // Big-endian byte arrays of equal length compare as numbers.
        let low = s.lexicographicallyPrecedes(other) || s == other ? s : other
        return Data(sig[..<32] + low)
    }

    static func th3(th2: Data, sigH: Data) -> Data {
        sha256(th2, lowS(sigH))
    }

    static func th2(
        mode: HandshakeMode, hostID: KeyID, deviceID: KeyID,
        eD: Data, nD: Data, eH: Data, nH: Data
    ) -> Data {
        sha256(Data("denrei-hs/1".utf8), Data([mode.rawValue]), hostID.bytes, deviceID.bytes, eD, nD, eH, nH)
    }

    static func ecdh(_ key: P256.KeyAgreement.PrivateKey, _ peer: Data) throws(DenreiError) -> Data {
        guard let pub = try? P256.KeyAgreement.PublicKey(sec1: peer),
              let shared = try? key.sharedSecretFromKeyAgreement(with: pub)
        else { throw .malformed("ephemeral key") }
        return shared.withUnsafeBytes { Data($0) }
    }
}

public enum HandshakeMode: UInt8, Sendable {
    /// A paired device, authenticated by its signing key.
    case device = 0
    /// A new device, authenticated by the pairing ticket.
    case pairing = 1
}

/// Ephemeral key and nonce for one handshake. Random in use; fixed only in tests, so it isn't public.
struct Ephemeral: Sendable {
    let key: P256.KeyAgreement.PrivateKey
    let nonce: Data

    init(key: P256.KeyAgreement.PrivateKey, nonce: Data) {
        precondition(nonce.count == 32, "handshake nonces are 32 bytes")
        self.key = key
        self.nonce = nonce
    }

    static func random() -> Ephemeral {
        var rng = SystemRandomNumberGenerator()
        return Ephemeral(key: .init(), nonce: Data((0..<32).map { _ in UInt8.random(in: .min ... .max, using: &rng) }))
    }

    var publicKey: Data { key.publicKey.x963Representation }
}

/// How the device proves itself in M3.
public enum DeviceAuth: Sendable {
    case key(any MessageSigner)
    /// The 32-byte pairing ticket secret `T`.
    case ticket(Data)
}

/// How the host checks M3.
public enum HostCheck: Sendable {
    case key(P256.Signing.PublicKey)
    case ticket(Data)
}

/// Device side of the handshake, after sending M1.
///
/// Noncopyable, and `finish` consumes it: finishing twice would make two channels with the
/// same keys, both counting records from zero, and so reuse AES-GCM nonces.
public struct DeviceHandshake: ~Copyable, Sendable {
    public let mode: HandshakeMode
    let hostKey: P256.Signing.PublicKey
    let deviceID: KeyID
    let ephemeral: Ephemeral
    /// The message to send.
    public let m1: Data

    /// Starts a handshake with a host whose key is pinned. Send `m1`.
    public static func start(mode: HandshakeMode, hostKey: P256.Signing.PublicKey, deviceID: KeyID) -> Self {
        start(mode: mode, hostKey: hostKey, deviceID: deviceID, ephemeral: .random())
    }

    static func start(
        mode: HandshakeMode, hostKey: P256.Signing.PublicKey, deviceID: KeyID, ephemeral: Ephemeral
    ) -> Self {
        let m1 = Data([Handshake.typeM1, Handshake.version, mode.rawValue])
            + deviceID.bytes + ephemeral.publicKey + ephemeral.nonce
        return Self(mode: mode, hostKey: hostKey, deviceID: deviceID, ephemeral: ephemeral, m1: m1)
    }

    /// Checks M2 and returns M3 and the channel. Consumes the handshake, even on failure.
    public consuming func finish(m2: Data, auth: DeviceAuth) throws(DenreiError) -> (m3: Data, channel: Channel) {
        let m2 = [UInt8](m2)
        if m2.first == Handshake.typeAbort {
            throw .aborted(String(decoding: m2.dropFirst(), as: UTF8.self))
        }
        guard m2.count == Handshake.m2Length, m2[0] == Handshake.typeM2 else { throw .malformed("m2") }
        let (eH, nH, sigH) = (Data(m2[1..<66]), Data(m2[66..<98]), Data(m2[98..<162]))
        let th2 = Handshake.th2(
            mode: mode, hostID: KeyID(publicKey: hostKey), deviceID: deviceID,
            eD: ephemeral.publicKey, nD: ephemeral.nonce, eH: eH, nH: nH)
        try hostKey.verify(sigH, over: th2)
        let th3 = Handshake.th3(th2: th2, sigH: sigH)
        var m3 = Data([Handshake.typeM3])
        switch (mode, auth) {
        case (.device, .key(let signer)): m3 += try signer.signature(over: th3)
        case (.pairing, .ticket(let ticket)):
            guard ticket.count == 32 else { throw .malformed("ticket") }
            m3 += Data(HMAC<SHA256>.authenticationCode(for: th3, using: SymmetricKey(data: ticket)))
        default: throw .malformed("auth does not match mode")
        }
        let shared = try Handshake.ecdh(ephemeral.key, eH)
        return (m3, Channel(role: .device, shared: shared, th3: th3))
    }
}

/// Host side of the handshake, after sending M2. Noncopyable for the same reason as
/// `DeviceHandshake`.
public struct HostHandshake: ~Copyable, Sendable {
    public let mode: HandshakeMode
    public let deviceID: KeyID
    let th3: Data
    let shared: Data
    /// The message to send.
    public let m2: Data

    /// Peeks at M1 without answering it: the mode and the claimed device id.
    public static func peek(m1: Data) throws(DenreiError) -> (mode: HandshakeMode, deviceID: KeyID) {
        let m1 = [UInt8](m1)
        guard m1.count == Handshake.m1Length, m1[0] == Handshake.typeM1 else { throw .malformed("m1") }
        guard m1[1] == Handshake.version else { throw .unsupportedVersion(m1[1]) }
        guard let mode = HandshakeMode(rawValue: m1[2]) else { throw .malformed("mode") }
        return (mode, try KeyID(bytes: m1[3..<19]))
    }

    /// Answers M1. Send `m2`.
    public static func respond(hostKey: some MessageSigner, m1: Data) throws(DenreiError) -> Self {
        try respond(hostKey: hostKey, m1: m1, ephemeral: .random())
    }

    static func respond(hostKey: some MessageSigner, m1: Data, ephemeral: Ephemeral) throws(DenreiError) -> Self {
        let (mode, deviceID) = try peek(m1: m1)
        let m1 = [UInt8](m1)
        let (eD, nD) = (Data(m1[19..<84]), Data(m1[84..<116]))
        let eH = ephemeral.publicKey
        let th2 = Handshake.th2(
            mode: mode, hostID: hostKey.id, deviceID: deviceID, eD: eD, nD: nD, eH: eH, nH: ephemeral.nonce)
        let sigH = try hostKey.signature(over: th2)
        let th3 = Handshake.th3(th2: th2, sigH: sigH)
        let shared = try Handshake.ecdh(ephemeral.key, eD)
        let m2 = Data([Handshake.typeM2]) + eH + ephemeral.nonce + sigH
        return Self(mode: mode, deviceID: deviceID, th3: th3, shared: shared, m2: m2)
    }

    /// Checks M3 and returns the channel. Consumes the handshake, even on failure.
    public consuming func finish(m3: Data, check: HostCheck) throws(DenreiError) -> Channel {
        guard m3.first == Handshake.typeM3 else { throw .malformed("m3") }
        let proof = Data(m3.dropFirst())
        switch (mode, check) {
        case (.device, .key(let key)):
            guard KeyID(publicKey: key) == deviceID else { throw .badSignature }
            try key.verify(proof, over: th3)
        case (.pairing, .ticket(let ticket)):
            guard ticket.count == 32 else { throw .malformed("ticket") }
            guard HMAC<SHA256>.isValidAuthenticationCode(proof, authenticating: th3, using: SymmetricKey(data: ticket))
            else { throw .badSignature }
        default:
            throw .malformed("check does not match mode")
        }
        return Channel(role: .host, shared: shared, th3: th3)
    }
}

/// Proof that a pairing device holds its new signing key, bound to the pairing channel:
/// `Sign(device, "denrei-pair/1" || TH3)`.
public enum PairingProof {
    public static func make(signer: some MessageSigner, th3: Data) throws(DenreiError) -> Data {
        try signer.signature(over: Data("denrei-pair/1".utf8) + th3)
    }

    /// Checks the proof, and that the key is the one behind the device id the handshake used.
    public static func verify(
        _ proof: Data, deviceID: KeyID, deviceKey: P256.Signing.PublicKey, th3: Data
    ) throws(DenreiError) {
        guard KeyID(publicKey: deviceKey) == deviceID else { throw .badSignature }
        try deviceKey.verify(proof, over: Data("denrei-pair/1".utf8) + th3)
    }
}

// Channel resumption (docs/spec/06-security.md#channel-resumption).
//
//   R1  05 | version(1) | device_id(16) | channel_id(16) | nD(32)
//   R2  06 | nH(32) | next_h(u64 BE) | macH(32)
//   R3  07 | next_d(u64 BE) | macD(32)
//   R4  08 | macA(32)
//
//   TR2  = SHA-256("denrei-resume/1" || device_id || channel_id || nD || nH || u64(next_h))
//   macH = HMAC-SHA-256(resume, "denrei/1 resume host" || TR2)
//   macD = HMAC-SHA-256(resume, "denrei/1 resume device" || TR2 || u64(next_d))
//   macA = HMAC-SHA-256(resume, "denrei/1 resume done" || TR2 || u64(next_d))

public enum Resumption {
    public static let typeR1: UInt8 = 0x05
    public static let typeR2: UInt8 = 0x06
    public static let typeR3: UInt8 = 0x07
    public static let typeR4: UInt8 = 0x08

    static let r1Length = 1 + 1 + 16 + 16 + 32
    static let r2Length = 1 + 32 + 8 + 32
    static let r3Length = 1 + 8 + 32
    static let r4Length = 1 + 32

    static func tr2(deviceID: KeyID, channelID: Data, nD: Data, nH: Data, nextH: UInt64) -> Data {
        sha256(Data("denrei-resume/1".utf8), deviceID.bytes, channelID, nD, nH, nextH.bigEndianBytes)
    }

    static func mac(_ channel: Channel, _ label: String, _ parts: Data...) -> Data {
        var h = HMAC<SHA256>(key: SymmetricKey(data: channel.resume))
        h.update(data: Data(label.utf8))
        for p in parts { h.update(data: p) }
        return Data(h.finalize())
    }

    /// Checks a MAC in constant time.
    static func check(_ channel: Channel, _ label: String, _ parts: Data..., mac: Data) -> Bool {
        return HMAC<SHA256>.isValidAuthenticationCode(
            mac, authenticating: Data(label.utf8) + parts.reduce(Data(), +),
            using: SymmetricKey(data: channel.resume))
    }

    /// The reason of an `abort`. Answering R1, it gives the channel up; answering R3, only
    /// the transport.
    static func aborted(_ message: Data) -> String? {
        message.first == Handshake.typeAbort ? String(decoding: message.dropFirst(), as: UTF8.self) : nil
    }
}

/// Device side of a channel resumption, after sending R1. `finish` consumes it: each R1 is
/// answered once.
public struct DeviceResume: ~Copyable, Sendable {
    let deviceID: KeyID
    let nD: Data
    /// The message to send, in place of M1.
    public let r1: Data

    /// Starts resuming `channel` on a new transport, with a fresh nonce. Send `r1`.
    public static func start(_ channel: Channel, deviceID: KeyID) -> Self {
        var rng = SystemRandomNumberGenerator()
        return start(channel, deviceID: deviceID, nD: Data((0..<32).map { _ in UInt8.random(in: .min ... .max, using: &rng) }))
    }

    static func start(_ channel: Channel, deviceID: KeyID, nD: Data) -> Self {
        precondition(nD.count == 32, "resumption nonces are 32 bytes")
        let r1 = Data([Resumption.typeR1, Handshake.version]) + deviceID.bytes + channel.channelID + nD
        return Self(deviceID: deviceID, nD: nD, r1: r1)
    }

    /// Checks R2 (`macH`, then that `next_h` is at most what was sent) and returns R3,
    /// `next_h` (the records to send again start there, `Channel.resend(from:)`) and what to
    /// check R4 against. An `abort` throws `.aborted`: the host doesn't keep the channel. A
    /// wrong `macH` throws `.badSignature` (the channel is kept); a `next_h` above what was
    /// sent throws `.resumePoint` (the channel ends). R3's `next_d` is the channel's next
    /// expected seq when this runs: call it as R3 is sent.
    public consuming func finish(_ channel: Channel, r2: Data) throws(DenreiError) -> (r3: Data, nextH: UInt64, confirm: ResumeConfirm) {
        if let why = Resumption.aborted(r2) { throw .aborted(why) }
        let r2 = [UInt8](r2)
        guard r2.count == Resumption.r2Length, r2[0] == Resumption.typeR2 else { throw .malformed("r2") }
        let nH = Data(r2[1..<33])
        let nextH = UInt64(bigEndianBytes: r2[33..<41])
        let tr2 = Resumption.tr2(deviceID: deviceID, channelID: channel.channelID, nD: nD, nH: nH, nextH: nextH)
        guard Resumption.check(channel, "denrei/1 resume host", tr2, mac: Data(r2[41..<73])) else { throw .badSignature }
        // Authenticated, but asks for records never sent: the channel can't go on.
        guard nextH <= channel.nextSeq else { throw .resumePoint }
        let nextD = channel.nextExpected
        let r3 = Data([Resumption.typeR3]) + nextD.bigEndianBytes
            + Resumption.mac(channel, "denrei/1 resume device", tr2, nextD.bigEndianBytes)
        return (r3, nextH, ResumeConfirm(tr2: tr2, nextD: nextD))
    }
}

/// What the device checks the host's R4 against.
public struct ResumeConfirm: Sendable {
    let tr2: Data
    let nextD: UInt64

    /// Checks R4: the host moved the channel to this transport. An `abort` in its place
    /// throws `.notResumed`: unlike one answering R1, it doesn't end the channel.
    public func check(_ channel: Channel, r4: Data) throws(DenreiError) {
        if let why = Resumption.aborted(r4) { throw .notResumed(why) }
        guard r4.count == Resumption.r4Length, r4.first == Resumption.typeR4 else { throw .malformed("r4") }
        guard Resumption.check(channel, "denrei/1 resume done", tr2, nextD.bigEndianBytes, mac: Data(r4.dropFirst()))
        else { throw .badSignature }
    }
}

/// Host side of a channel resumption, after sending R2: the tests' host, and a check of the
/// device side.
public struct HostResume: ~Copyable, Sendable {
    let tr2: Data
    /// The message to send.
    public let r2: Data

    /// Peeks at R1: the device and the channel it names.
    public static func peek(r1: Data) throws(DenreiError) -> (deviceID: KeyID, channelID: Data) {
        let r1 = [UInt8](r1)
        guard r1.count == Resumption.r1Length, r1[0] == Resumption.typeR1 else { throw .malformed("r1") }
        guard r1[1] == Handshake.version else { throw .unsupportedVersion(r1[1]) }
        return (try KeyID(bytes: r1[2..<18]), Data(r1[18..<34]))
    }

    /// Answers R1 for `channel`, the one it names, with a fresh `nH`.
    public static func respond(_ channel: Channel, r1: Data, nH: Data? = nil) throws(DenreiError) -> Self {
        let (deviceID, channelID) = try peek(r1: r1)
        guard channelID == channel.channelID else { throw .malformed("r1 channel") }
        var rng = SystemRandomNumberGenerator()
        let nH = nH ?? Data((0..<32).map { _ in UInt8.random(in: .min ... .max, using: &rng) })
        let nextH = channel.nextExpected
        let tr2 = Resumption.tr2(
            deviceID: deviceID, channelID: channelID, nD: Data([UInt8](r1)[34..<66]), nH: nH, nextH: nextH)
        let r2 = Data([Resumption.typeR2]) + nH + nextH.bigEndianBytes + Resumption.mac(channel, "denrei/1 resume host", tr2)
        return Self(tr2: tr2, r2: r2)
    }

    /// Checks R3 and returns `next_d` (the records to send again start there) and R4, to
    /// send once the channel has moved to this transport.
    public consuming func finish(_ channel: Channel, r3: Data) throws(DenreiError) -> (nextD: UInt64, r4: Data) {
        let r3 = [UInt8](r3)
        guard r3.count == Resumption.r3Length, r3[0] == Resumption.typeR3 else { throw .malformed("r3") }
        let nextD = Data(r3[1..<9])
        guard Resumption.check(channel, "denrei/1 resume device", tr2, nextD, mac: Data(r3[9..<41])) else {
            throw .badSignature
        }
        let next = UInt64(bigEndianBytes: r3[1..<9])
        guard next <= channel.nextSeq else { throw .resumePoint }
        return (next, Data([Resumption.typeR4]) + Resumption.mac(channel, "denrei/1 resume done", tr2, nextD))
    }
}
