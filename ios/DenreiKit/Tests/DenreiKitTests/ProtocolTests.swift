import CryptoKit
import Foundation
import Testing

@testable import DenreiKit

@Suite struct EncodingTests {
    @Test func base64URLIsStrict() throws {
        for n in 0..<8 {
            let bytes = Data((0..<n).map { UInt8(truncatingIfNeeded: $0 * 37 + 200) })
            let text = Base64URL.encode(bytes)
            #expect(!text.contains("=") && !text.contains("+") && !text.contains("/"))
            #expect(try Base64URL.decode(text) == bytes)
        }
        #expect(Base64URL.encode(Data([0xfb, 0xff])) == "-_8")
        for bad in ["QQ==", "QR", "Q", "QUJD+", "QU JD", "QUJD/"] {
            #expect(throws: DenreiError.encoding("base64")) { try Base64URL.decode(bad) }
        }
    }

    @Test func idsAreStrict() throws {
        let id = try KeyID(bytes: Data(repeating: 0xab, count: 16))
        #expect(id.text.count == 26 && id.text == id.text.lowercased())
        #expect(try KeyID(text: id.text) == id)
        for bad in [String(id.text.dropLast()), id.text + "a", String(id.text.dropLast()) + "1",
                    String(id.text.dropLast()) + "b", String(id.text.dropLast()) + "\u{212A}"] {
            #expect(throws: DenreiError.encoding("id")) { try KeyID(text: bad) }
        }
        #expect(throws: DenreiError.encoding("id")) { try KeyID(bytes: Data(count: 15)) }
    }
}

@Suite struct ChannelTests {
    let host = P256.Signing.PrivateKey()
    let device = P256.Signing.PrivateKey()

    func connect(mode: HandshakeMode = .device) throws -> (device: Channel, host: Channel) {
        let deviceID = KeyID(publicKey: device.publicKey)
        let d = DeviceHandshake.start(mode: mode, hostKey: host.publicKey, deviceID: deviceID)
        let h = try HostHandshake.respond(hostKey: host, m1: d.m1)
        let ticket = Data(repeating: 9, count: 32)
        let (m3, dc) = try d.finish(m2: h.m2, auth: mode == .device ? .key(device) : .ticket(ticket))
        let hc = try h.finish(m3: m3, check: mode == .device ? .key(device.publicKey) : .ticket(ticket))
        #expect(dc.channelID == hc.channelID && dc.th3 == hc.th3 && dc.resume == hc.resume)
        #expect(dc.fingerprint == hc.fingerprint)
        return (dc, hc)
    }

    /// How the device's `finish` goes against a fresh host. A handshake is consumed by
    /// `finish`, so it can't be finished inside an `#expect` closure.
    func deviceFinish(
        mode: HandshakeMode = .device, pinned: P256.Signing.PublicKey? = nil, auth: DeviceAuth,
        m2 edit: (Data) -> Data = { $0 }
    ) throws -> DenreiError? {
        let d = DeviceHandshake.start(
            mode: mode, hostKey: pinned ?? host.publicKey, deviceID: KeyID(publicKey: device.publicKey))
        let h = try HostHandshake.respond(hostKey: host, m1: d.m1)
        do {
            _ = try d.finish(m2: edit(h.m2), auth: auth)
            return nil
        } catch {
            return error
        }
    }

    /// How the host's `finish` goes after a device that proved itself with `auth`.
    func hostFinish(mode: HandshakeMode = .device, auth: DeviceAuth, check: HostCheck) throws -> DenreiError? {
        let d = DeviceHandshake.start(mode: mode, hostKey: host.publicKey, deviceID: KeyID(publicKey: device.publicKey))
        let h = try HostHandshake.respond(hostKey: host, m1: d.m1)
        let (m3, _) = try d.finish(m2: h.m2, auth: auth)
        do {
            _ = try h.finish(m3: m3, check: check)
            return nil
        } catch {
            return error
        }
    }

    @Test(arguments: [HandshakeMode.device, .pairing])
    func recordsFlowAndAcknowledge(mode: HandshakeMode) throws {
        let (dc, hc) = try connect(mode: mode)
        let r0 = try dc.seal(Data("hello".utf8))
        let r1 = try dc.seal(Data("world".utf8))
        #expect(try hc.open(r0) == Data("hello".utf8))
        #expect(try hc.open(r0) == nil, "duplicate dropped")
        #expect(try hc.open(r1) == Data("world".utf8))
        #expect(try dc.open(hc.seal(Data())) == Data())
        #expect(dc.peerAck == 2)
    }

    @Test func rejectsBadRecords() throws {
        let (dc, hc) = try connect()
        _ = try dc.seal(Data("skipped".utf8))
        let gap = try dc.seal(Data("x".utf8))
        #expect(throws: DenreiError.outOfOrder) { try hc.open(gap) }

        let (dc2, hc2) = try connect()
        var tampered = try dc2.seal(Data("x".utf8))
        tampered[tampered.count - 1] ^= 1
        #expect(throws: DenreiError.crypto) { try hc2.open(tampered) }
        #expect(throws: DenreiError.malformed("record")) { try dc2.open(Handshake.abort(reason: "forged")) }
        #expect(throws: DenreiError.tooLarge) { try dc2.seal(Data(count: Channel.maxPlaintext + 1)) }
        _ = try dc2.seal(Data(count: Channel.maxPlaintext))
    }

    @Test func rejectsAcksBeyondWhatWasSent() throws {
        let (dc, hc) = try connect()
        // The host claims to have received a record the device never sent.
        hc.recvNext = 1
        let r = try hc.seal(Data("x".utf8))
        #expect(throws: DenreiError.malformed("ack")) { try dc.open(r) }
        var big = r
        big.append(Data(count: Channel.maxPlaintext + 1))
        #expect(throws: DenreiError.tooLarge) { try dc.open(big) }
    }

    @Test func enforcesLimits() throws {
        let (dc, _) = try connect()
        dc.sendSeq = Channel.maxRecords
        #expect(throws: DenreiError.exhausted) { try dc.seal(Data()) }
        dc.sendSeq = 0
        dc.sentBytes = Channel.maxKeyBytes
        #expect(throws: DenreiError.exhausted) { try dc.seal(Data([1])) }
    }

    @Test func capsInboundBytes() throws {
        let (dc, hc) = try connect()
        // The host has received all but two bytes of the key's limit.
        hc.recvBytes = Channel.maxKeyBytes - 2
        #expect(try hc.open(dc.seal(Data([1, 2]))) == Data([1, 2]))
        #expect(hc.recvBytes == Channel.maxKeyBytes)
        #expect(try hc.open(dc.seal(Data())) == Data())
        let over = try dc.seal(Data([3]))
        #expect(throws: DenreiError.exhausted) { try hc.open(over) }
        #expect(hc.recvNext == 2, "the rejected record isn't counted")
    }

    @Test func handshakeFailures() throws {
        let other = P256.Signing.PrivateKey()
        let ticket = Data(repeating: 9, count: 32)

        // The device pinned a different host key.
        #expect(try deviceFinish(pinned: other.publicKey, auth: .key(device)) == .badSignature)
        // The device signs with a key the host doesn't have.
        #expect(try hostFinish(auth: .key(other), check: .key(device.publicKey)) == .badSignature)
        // A valid signature from a key that isn't behind the claimed device id.
        #expect(try hostFinish(auth: .key(other), check: .key(other.publicKey)) == .badSignature)
        #expect(try deviceFinish(auth: .ticket(ticket)) == .malformed("auth does not match mode"))
        #expect(try hostFinish(auth: .key(device), check: .ticket(ticket)) == .malformed("check does not match mode"))
        #expect(try hostFinish(auth: .key(device), check: .key(device.publicKey)) == nil)

        // A wrong pairing ticket.
        #expect(try hostFinish(mode: .pairing, auth: .ticket(Data(repeating: 1, count: 32)), check: .ticket(ticket))
            == .badSignature)
        #expect(try hostFinish(mode: .pairing, auth: .ticket(ticket), check: .ticket(ticket)) == nil)

        // Aborts, versions and malformed messages.
        #expect(try deviceFinish(mode: .pairing, auth: .ticket(ticket), m2: { _ in Handshake.abort(reason: "update the app") })
            == .aborted("update the app"))
        #expect(try deviceFinish(mode: .pairing, auth: .ticket(ticket), m2: { $0.dropLast() }) == .malformed("m2"))
        let m1 = DeviceHandshake.start(
            mode: .device, hostKey: host.publicKey, deviceID: KeyID(publicKey: device.publicKey)).m1
        var v2 = m1
        v2[1] = 2
        #expect(throws: DenreiError.unsupportedVersion(2)) { try HostHandshake.peek(m1: v2) }
        var badMode = m1
        badMode[2] = 2
        #expect(throws: DenreiError.malformed("mode")) { try HostHandshake.peek(m1: badMode) }
        #expect(throws: DenreiError.malformed("m1")) { try HostHandshake.peek(m1: m1.dropLast()) }
    }
}
