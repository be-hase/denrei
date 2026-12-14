import CryptoKit
import Foundation
import Testing

@testable import RCAKit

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
            #expect(throws: RCAError.encoding("base64")) { try Base64URL.decode(bad) }
        }
    }

    @Test func idsAreStrict() throws {
        let id = try KeyID(bytes: Data(repeating: 0xab, count: 16))
        #expect(id.text.count == 26 && id.text == id.text.lowercased())
        #expect(try KeyID(text: id.text) == id)
        for bad in [String(id.text.dropLast()), id.text + "a", String(id.text.dropLast()) + "1",
                    String(id.text.dropLast()) + "b", String(id.text.dropLast()) + "\u{212A}"] {
            #expect(throws: RCAError.encoding("id")) { try KeyID(text: bad) }
        }
        #expect(throws: RCAError.encoding("id")) { try KeyID(bytes: Data(count: 15)) }
    }
}

@Suite struct ChannelTests {
    let host = P256.Signing.PrivateKey()
    let device = P256.Signing.PrivateKey()

    func connect(mode: HandshakeMode = .device) throws -> (device: Channel, host: Channel) {
        let deviceID = KeyID(publicKey: device.publicKey)
        let (d, m1) = DeviceHandshake.start(mode: mode, hostKey: host.publicKey, deviceID: deviceID)
        let (h, m2) = try HostHandshake.respond(hostKey: host, m1: m1)
        let ticket = Data(repeating: 9, count: 32)
        let (m3, dc) = try d.finish(m2: m2, auth: mode == .device ? .key(device) : .ticket(ticket))
        let hc = try h.finish(m3: m3, check: mode == .device ? .key(device.publicKey) : .ticket(ticket))
        #expect(dc.channelID == hc.channelID && dc.th3 == hc.th3 && dc.resume == hc.resume)
        #expect(dc.fingerprint == hc.fingerprint)
        return (dc, hc)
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
        #expect(throws: RCAError.outOfOrder) { try hc.open(gap) }

        let (dc2, hc2) = try connect()
        var tampered = try dc2.seal(Data("x".utf8))
        tampered[tampered.count - 1] ^= 1
        #expect(throws: RCAError.crypto) { try hc2.open(tampered) }
        #expect(throws: RCAError.malformed("record")) { try dc2.open(Handshake.abort(reason: "forged")) }
        #expect(throws: RCAError.tooLarge) { try dc2.seal(Data(count: Channel.maxPlaintext + 1)) }
        _ = try dc2.seal(Data(count: Channel.maxPlaintext))
    }

    @Test func rejectsAcksBeyondWhatWasSent() throws {
        let (dc, hc) = try connect()
        // The host claims to have received a record the device never sent.
        hc.recvNext = 1
        let r = try hc.seal(Data("x".utf8))
        #expect(throws: RCAError.malformed("ack")) { try dc.open(r) }
        var big = r
        big.append(Data(count: Channel.maxPlaintext + 1))
        #expect(throws: RCAError.tooLarge) { try dc.open(big) }
    }

    @Test func enforcesLimits() throws {
        let (dc, _) = try connect()
        dc.sendSeq = Channel.maxRecords
        #expect(throws: RCAError.exhausted) { try dc.seal(Data()) }
        dc.sendSeq = 0
        dc.sentBytes = Channel.maxKeyBytes
        #expect(throws: RCAError.exhausted) { try dc.seal(Data([1])) }
    }

    @Test func handshakeFailures() throws {
        let other = P256.Signing.PrivateKey()
        let deviceID = KeyID(publicKey: device.publicKey)

        // The device pinned a different host key.
        var (d, m1) = DeviceHandshake.start(mode: .device, hostKey: other.publicKey, deviceID: deviceID)
        var (h, m2) = try HostHandshake.respond(hostKey: host, m1: m1)
        #expect(throws: RCAError.badSignature) { try d.finish(m2: m2, auth: .key(device)) }

        // The device signs with a key the host doesn't have.
        (d, m1) = DeviceHandshake.start(mode: .device, hostKey: host.publicKey, deviceID: deviceID)
        (h, m2) = try HostHandshake.respond(hostKey: host, m1: m1)
        var (m3, _) = try d.finish(m2: m2, auth: .key(other))
        #expect(throws: RCAError.badSignature) { try h.finish(m3: m3, check: .key(device.publicKey)) }
        // A valid signature from a key that isn't behind the claimed device id.
        #expect(throws: RCAError.badSignature) { try h.finish(m3: m3, check: .key(other.publicKey)) }
        #expect(throws: RCAError.malformed("auth does not match mode")) {
            try d.finish(m2: m2, auth: .ticket(Data(count: 32)))
        }
        #expect(throws: RCAError.malformed("check does not match mode")) {
            try h.finish(m3: m3, check: .ticket(Data(count: 32)))
        }

        // A wrong pairing ticket.
        (d, m1) = DeviceHandshake.start(mode: .pairing, hostKey: host.publicKey, deviceID: deviceID)
        (h, m2) = try HostHandshake.respond(hostKey: host, m1: m1)
        (m3, _) = try d.finish(m2: m2, auth: .ticket(Data(repeating: 1, count: 32)))
        #expect(throws: RCAError.badSignature) { try h.finish(m3: m3, check: .ticket(Data(repeating: 9, count: 32))) }

        // Aborts, versions and malformed messages.
        #expect(throws: RCAError.aborted("update the app")) {
            try d.finish(m2: Handshake.abort(reason: "update the app"), auth: .ticket(Data(count: 32)))
        }
        #expect(throws: RCAError.malformed("m2")) { try d.finish(m2: m2.dropLast(), auth: .ticket(Data(count: 32))) }
        var v2 = m1
        v2[1] = 2
        #expect(throws: RCAError.unsupportedVersion(2)) { try HostHandshake.peek(m1: v2) }
        var badMode = m1
        badMode[2] = 2
        #expect(throws: RCAError.malformed("mode")) { try HostHandshake.peek(m1: badMode) }
        #expect(throws: RCAError.malformed("m1")) { try HostHandshake.peek(m1: m1.dropLast()) }
    }
}

@Suite struct FrameTests {
    @Test func controlMessagesRoundTrip() throws {
        let messages: [Control] = [
            .challenge(c: "abc"), .auth(key: nil, sig: "s"), .auth(key: "k", sig: "s"), .pairAuth(hash: "h"),
            .ready(peer: nil), .ready(peer: "p"), .peer(peer: "p", device: nil, online: false, pairing: true),
            .host(online: true), .devices(list: "{}", sig: "s"), .pairOpen(hash: "h", ttl: 300), .pairClose(hash: nil), .pairClose(hash: "h"),
            .kick(peer: "p"), .error(code: "offline", peer: "p", message: nil), .ack(what: nil, version: nil, digest: nil), .ack(what: "devices", version: 2, digest: "d"),
        ]
        for m in messages {
            let frame = try Frame.control(m)
            #expect(try Frame.decode(frame.encode()).controlMessage() == m)
        }
        let json = Data(#"{"t":"peer","peer":"p","online":true,"extra":1}"#.utf8)
        #expect(try Frame(kind: Frame.kindControl, payload: json).controlMessage()
            == .peer(peer: "p", device: nil, online: true, pairing: false))
        #expect(throws: RCAError.malformed("control")) {
            try Frame(kind: Frame.kindControl, payload: Data(#"{"t":"nope"}"#.utf8)).controlMessage()
        }
        let auth = String(decoding: try Frame.control(.auth(key: nil, sig: "s")).payload, as: UTF8.self)
        #expect(!auth.contains("key"))
    }

    @Test func framesAreBounded() throws {
        let max = Frame.data(Data(count: Frame.maxPayload)).encode()
        #expect(try Frame.decode(max).payload.count == Frame.maxPayload)
        #expect(throws: RCAError.tooLarge) { try Frame.decode(max + [0]) }
        #expect(throws: RCAError.malformed("frame")) { try Frame.decode(Data([1, 0])) }
    }
}
