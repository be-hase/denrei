import CryptoKit
import Foundation
import Testing

@testable import RCAKit

/// Checks this package against `protocol/vectors/rca-1.json`.
@Suite struct VectorTests {
    let v = Vectors.shared

    @Test func keysAndIDs() throws {
        for key in v.keys {
            let sk = try P256.Signing.PrivateKey(rawRepresentation: key.secret)
            #expect(sk.publicKey.sec1 == key.public)
            let id = KeyID(publicKey: sk.publicKey)
            #expect(id.bytes == key.id_hex)
            #expect(id.text == key.id)
            #expect(try KeyID(text: key.id) == id)
            #expect(try KeyID(text: key.id.uppercased()) == id)
            #expect(try P256.Signing.PublicKey(sec1: key.public).sec1 == key.public)
        }
    }

    @Test(arguments: Vectors.shared.handshakes.map(\.name))
    func handshake(name: String) throws {
        let hs = v.handshakes.first { $0.name == name }!
        let mode = try #require(HandshakeMode(rawValue: hs.mode))
        let host = v.signingKey("host")
        let device = v.signingKey("device")
        let (hostID, deviceID) = (KeyID(publicKey: host.publicKey), KeyID(publicKey: device.publicKey))
        let eD = Ephemeral(key: try .init(rawRepresentation: hs.eD_secret), nonce: hs.nD)
        let eH = Ephemeral(key: try .init(rawRepresentation: hs.eH_secret), nonce: hs.nH)
        #expect(hs.nD.count == 32 && hs.nH.count == 32)

        // Device side: M1 is deterministic; M2 comes from the vector.
        let d = DeviceHandshake.start(mode: mode, hostKey: host.publicKey, deviceID: deviceID, ephemeral: eD)
        let m1 = d.m1
        #expect(m1 == hs.m1)
        let peeked = try HostHandshake.peek(m1: m1)
        #expect(peeked.mode == mode && peeked.deviceID == deviceID)
        let auth: DeviceAuth = mode == .device ? .key(device) : .ticket(try #require(hs.ticket))
        let (m3, dc) = try d.finish(m2: hs.m2, auth: auth)

        // The transcript, recomputed independently of the handshake code.
        let m2 = [UInt8](hs.m2)
        let (eHPub, sigH) = (Data(m2[1..<66]), Data(m2[98..<162]))
        #expect(eHPub == eH.key.publicKey.x963Representation)
        #expect(Data(m2[66..<98]) == hs.nH)
        let th2 = Data(SHA256.hash(data: Data("rca-hs/1".utf8) + [hs.mode] + hostID.bytes + deviceID.bytes
            + eD.key.publicKey.x963Representation + hs.nD + eHPub + hs.nH))
        #expect(th2 == hs.th2)
        try host.publicKey.verify(sigH, over: th2)
        #expect(Data(SHA256.hash(data: th2 + sigH)) == hs.th3)
        let shared = try eD.key.sharedSecretFromKeyAgreement(with: eH.key.publicKey).withUnsafeBytes { Data($0) }
        #expect(shared == hs.ecdh)
        let keys = ChannelKeys(shared: shared, th3: hs.th3)
        #expect(keys.d2h.withUnsafeBytes { Data($0) } == hs.k_d2h)
        #expect(keys.h2d.withUnsafeBytes { Data($0) } == hs.k_h2d)
        #expect(keys.channelID == hs.channel_id)
        #expect(keys.resume == hs.resume)

        // M3: the pairing MAC is deterministic; a signature is verified, not compared.
        if mode == .pairing {
            #expect(m3 == hs.m3)
        } else {
            #expect(m3.count == 65 && m3.first == Handshake.typeM3)
            try device.publicKey.verify(m3.dropFirst(), over: hs.th3)
            try device.publicKey.verify(hs.m3.dropFirst(), over: hs.th3)
        }
        #expect(dc.th3 == hs.th3)
        #expect(dc.channelID == hs.channel_id)
        #expect(dc.resume == hs.resume)
        #expect(dc.fingerprint == hs.fingerprint)

        // Host side, signing with the vector's sigH so its M2 matches byte for byte.
        let fixed = FixedSigner(publicKey: host.publicKey, signature: sigH)
        let h = try HostHandshake.respond(hostKey: fixed, m1: hs.m1, ephemeral: eH)
        #expect(h.m2 == hs.m2)
        let check: HostCheck = mode == .device ? .key(device.publicKey) : .ticket(hs.ticket!)
        let hc = try h.finish(m3: hs.m3, check: check)
        #expect(hc.channelID == hs.channel_id && hc.th3 == hs.th3 && hc.resume == hs.resume)
        // Our own M3 is accepted too (a fresh host state: `finish` consumed the first).
        let again = try HostHandshake.respond(hostKey: fixed, m1: hs.m1, ephemeral: eH)
        let ourM3Channel = try again.finish(m3: m3, check: check)
        #expect(ourM3Channel.channelID == hs.channel_id)

        // A real host signature differs, but still matches the vector's other bytes.
        let randomM2 = try HostHandshake.respond(hostKey: host, m1: hs.m1, ephemeral: eH).m2
        #expect(randomM2.prefix(98) == hs.m2.prefix(98))

        // Records in both directions: AES-GCM is deterministic for a given key and nonce.
        for r in hs.records {
            let (from, to) = r.dir == "d2h" ? (dc, hc) : (hc, dc)
            #expect(try from.seal(r.plaintext) == r.record)
            #expect(try to.open(r.record) == r.plaintext)
            let bytes = [UInt8](r.record)
            #expect(UInt64(bigEndianBytes: bytes[1..<9]) == r.seq)
            #expect(UInt64(bigEndianBytes: bytes[9..<17]) == r.ack)
        }
        #expect(dc.peerAck == 2)
        #expect(hc.peerAck == 1)

        if mode == .pairing {
            let ticket = try #require(hs.ticket)
            #expect(LocalTags.pairing(ticket: ticket) == hs.pairing_tag)
            try PairingProof.verify(
                try #require(hs.pairing_proof), deviceID: deviceID, deviceKey: device.publicKey, th3: hs.th3)
            let proof = try PairingProof.make(signer: device, th3: dc.th3)
            try PairingProof.verify(proof, deviceID: deviceID, deviceKey: device.publicKey, th3: hc.th3)
            #expect(throws: RCAError.badSignature) {
                try PairingProof.verify(proof, deviceID: hostID, deviceKey: host.publicKey, th3: hc.th3)
            }
        }
    }

    @Test func sealedVectorsOpen() throws {
        let host = v.signingKey("host")
        let device = v.signingKey("device")
        let (hostID, deviceID) = (KeyID(publicKey: host.publicKey), KeyID(publicKey: device.publicKey))
        for s in v.sealed {
            let kind: Sealed.Kind = s.kind == "command" ? .command : .push
            let sender = s.sender == "device" ? device : host
            let other = s.sender == "device" ? host : device
            let recipient = try P256.KeyAgreement.PrivateKey(rawRepresentation: s.recipient_box_secret)
            #expect(recipient.publicKey.x963Representation == s.recipient_box_public)
            #expect(Sealed.info(kind, hostID: hostID, deviceID: deviceID) == s.info)
            let opened = try Sealed.open(
                kind, hostID: hostID, deviceID: deviceID, sender: sender.publicKey, recipient: recipient,
                sealed: s.sealed)
            #expect(opened == s.payload)

            // Bound to the ids, the kind and the sender.
            #expect(throws: RCAError.self) {
                try Sealed.open(kind, hostID: deviceID, deviceID: hostID, sender: sender.publicKey,
                                recipient: recipient, sealed: s.sealed)
            }
            let otherKind: Sealed.Kind = kind == .command ? .push : .command
            #expect(throws: RCAError.self) {
                try Sealed.open(otherKind, hostID: hostID, deviceID: deviceID, sender: other.publicKey,
                                recipient: recipient, sealed: s.sealed)
            }
            #expect(throws: RCAError.badSignature) {
                try Sealed.open(kind, hostID: hostID, deviceID: deviceID, sender: other.publicKey,
                                recipient: recipient, sealed: s.sealed)
            }
            var tampered = s.sealed
            tampered[tampered.count - 1] ^= 1
            #expect(throws: RCAError.crypto) {
                try Sealed.open(kind, hostID: hostID, deviceID: deviceID, sender: sender.publicKey,
                                recipient: recipient, sealed: tampered)
            }

            // Our own sealing opens the same way.
            let resealed = try Sealed.seal(
                kind, hostID: hostID, deviceID: deviceID, signer: sender, recipient: recipient.publicKey,
                payload: s.payload)
            #expect(try Sealed.open(kind, hostID: hostID, deviceID: deviceID, sender: sender.publicKey,
                                    recipient: recipient, sealed: resealed) == s.payload)
        }
    }

    @Test func localPath() throws {
        let l = v.local
        for t in l.tags {
            #expect(LocalTags.discovery(key: l.discovery_key, day: t.day) == t.tag)
        }
        #expect(LocalFrame.maxPayload == l.max_frame)
        for f in l.frames {
            #expect(try LocalFrame.encode(f.payload) == f.frame)
            #expect(try LocalFrame.length(header: f.frame.prefix(4)) == f.payload.count)
        }
        for bad in l.invalid_headers {
            #expect(throws: RCAError.tooLarge) { try LocalFrame.length(header: bad) }
        }
    }

    @Test func fingerprintWordsMatchTheProtocolFile() throws {
        let text = try String(contentsOf: Vectors.repoRoot.appending(path: "protocol/fingerprint-words.txt"), encoding: .utf8)
        let words = text.split(separator: "\n").map(String.init)
        #expect(words.count == 256)
        #expect(fingerprintWords == words)
    }
}
