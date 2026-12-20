import CryptoKit
import Foundation
import Synchronization
import Testing

@testable import DenreiKit

/// The `relay` section of the shared vectors.
struct RelayVectors: Decodable {
    struct PairRelay: Decodable {
        let ticket, secret, `public`: String
    }

    struct Body: Decodable {
        let grant: Signed
        let request: Signed
    }

    struct PairOffer: Decodable {
        let attempt, box_key, proof, sign_key, ticket, ticket_hash: String
    }

    let grant: Signed
    let grant_json: String
    let pair_relay: PairRelay
    let pair_grant: Signed
    let pair_grant_json: String
    let message: String
    let body: Body
    let request_json: String
    let pair_offer: PairOffer

    static let shared: RelayVectors = {
        let url = Vectors.repoRoot.appending(path: "protocol/vectors/denrei-1.json")
        struct File: Decodable { let relay: RelayVectors }
        return try! JSONDecoder().decode(File.self, from: Data(contentsOf: url)).relay
    }()
}

@Suite struct RelayVectorTests {
    let v = RelayVectors.shared
    let host = Vectors.shared.signingKey("host")
    let device = Vectors.shared.signingKey("device")

    func text(_ signed: Signed) throws -> String {
        String(decoding: try Base64URL.decode(signed.body), as: UTF8.self)
    }

    @Test func theGrantOpensWithTheHostsKeyForItsSender() throws {
        #expect(try text(v.grant) == v.grant_json)
        let g = try Grant(v.grant, host: host.publicKey, sender: device.publicKey, purpose: .peer)
        #expect(g.expires == 1_765_700_000 + 90 * 86_400)
        #expect(g.valid(at: g.expires - 1) && !g.valid(at: g.expires))
        // For another sender, purpose or host, it doesn't open.
        #expect(throws: DenreiError.self) { try Grant(v.grant, host: host.publicKey, sender: host.publicKey, purpose: .peer) }
        #expect(throws: DenreiError.self) { try Grant(v.grant, host: host.publicKey, sender: device.publicKey, purpose: .pair) }
        #expect(throws: DenreiError.self) { try Grant(v.grant, host: device.publicKey, sender: device.publicKey, purpose: .peer) }
        // Signed by anyone else, it doesn't open either.
        let forged = Signed(body: v.grant.body, sig: Base64URL.encode(try device.sign(v.grant.signedBytes(RelayContext.grant))))
        #expect(throws: DenreiError.self) { try Grant(forged, host: device.publicKey, sender: device.publicKey, purpose: .peer) }
    }

    @Test func thePairingGrantNamesTheTicketsRelayKey() throws {
        let ticket = try #require(Data(hex: v.pair_relay.ticket))
        let key = RelayMessage.pairRelayKey(ticket: ticket)
        #expect(key.rawRepresentation == Data(hex: v.pair_relay.secret))
        #expect(key.publicKey.sec1 == Data(hex: v.pair_relay.public))
        #expect(try text(v.pair_grant) == v.pair_grant_json)
        let g = try Grant(v.pair_grant, host: host.publicKey, sender: key.publicKey, purpose: .pair)
        #expect(g.expires == 1_765_700_300)
        // A pairing link carries it as body.sig.
        #expect(try Signed(dotted: v.pair_grant.dotted) == v.pair_grant)
        #expect(throws: DenreiError.self) { try Signed(dotted: "a.b.c") }
        #expect(throws: DenreiError.self) { try Signed(dotted: ".b") }
    }

    @Test func theMessageNamesTheDevice() throws {
        let id = KeyID(publicKey: device.publicKey)
        #expect(RelayMessage.text(deviceID: id, sealed: Data("sealed message".utf8)) == v.message)
    }

    @Test func aRequestSignedHereReadsLikeTheDaemons() throws {
        #expect(v.body.grant == v.grant)
        #expect(try text(v.body.request) == v.request_json)
        struct RequestBody: Decodable, Equatable {
            let v: Int
            let id: String
            let t: UInt64
            let grant: String
            let message: String
        }
        let r = try v.body.request.open(RequestBody.self, key: device.publicKey, context: RelayContext.request)
        #expect(r.grant == v.grant.sig && r.message == v.message)
        let mine = try RelayMessage.request(message: v.message, grant: v.grant, signer: device, id: r.id, t: r.t)
        #expect(mine.body == v.body.request.body)
        #expect(try mine.open(RequestBody.self, key: device.publicKey, context: RelayContext.request) == r)
    }

    @Test func thePairOfferProofIsRecomputed() throws {
        let o = v.pair_offer
        let ticket = try #require(Data(hex: o.ticket))
        #expect(Data(SHA256.hash(data: ticket)) == Data(hex: o.ticket_hash))
        let proof = SignalMessage.pairOfferProof(
            ticket: ticket, attempt: try #require(Data(hex: o.attempt)), signKey: try #require(Data(hex: o.sign_key)),
            boxKey: try #require(Data(hex: o.box_key)))
        #expect(proof == Data(hex: o.proof))
    }

    @Test func jsonTextEscapesAsSerdeDoes() {
        let text = JSONText.object([("a", .string("q\"\\/\n\u{01}é")), ("b", .uint(.max)), ("c", .bool(false))])
        #expect(text.serialized == #"{"a":"q\"\\/\n\u0001é","b":18446744073709551615,"c":false}"#)
    }
}

// MARK: - The host's grant

/// A grant `host` issues to `sender`.
func grant(
    host: P256.Signing.PrivateKey, sender: P256.Signing.PublicKey, purpose: GrantPurpose = .peer, expires: UInt64
) throws -> Signed {
    try Signed.seal(
        .object([
            ("v", .uint(1)), ("host", .string(Base64URL.encode(host.publicKey.sec1))),
            ("sender", .string(Base64URL.encode(sender.sec1))), ("purpose", .string(purpose.rawValue)),
            ("expires", .uint(expires)),
        ]), signer: host, context: RelayContext.grant)
}

@Suite struct HostGrantTests {
    let device = P256.Signing.PrivateKey()
    let hostKey = P256.Signing.PrivateKey()
    let t0: UInt64 = 1_765_700_000

    func pairedHost() -> PairedHost {
        var host = PairedHost(key: hostKey.publicKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                              discoveryKey: nil, enrollment: 1_765_600_000_000)
        host.restore(discoveryKey: Data(repeating: 1, count: 32), epoch: 0)
        return host
    }

    func hostGrant(_ expires: UInt64, sender: P256.Signing.PublicKey? = nil, purpose: GrantPurpose = .peer) throws -> Signed {
        try grant(host: hostKey, sender: sender ?? device.publicKey, purpose: purpose, expires: expires)
    }

    @Test func keepsTheGrantThatLastsLongest() throws {
        var host = pairedHost()
        let first = try hostGrant(t0 + 1000)
        let changed1 = host.update(grant: first, device: device.publicKey, now: t0)
        #expect(changed1)
        let changed2 = host.update(grant: first, device: device.publicKey, now: t0)
        #expect(!changed2, "the same one")
        let changed3 = host.update(grant: try hostGrant(t0 + 500), device: device.publicKey, now: t0)
        #expect(!changed3, "an older one")
        let later = try hostGrant(t0 + 2000)
        let changed4 = host.update(grant: later, device: device.publicKey, now: t0)
        #expect(changed4)
        #expect(host.usableGrant(device: device.publicKey, now: t0) == later)
        #expect(host.usableGrant(device: device.publicKey, now: t0 + 2000) == nil, "expired")
        let stored = try JSONDecoder().decode(PairedHost.self, from: JSONEncoder().encode(host))
        #expect(stored.grant == later)
    }

    @Test func ignoresGrantsThatArentTheHostsOwnForThisDevice() throws {
        var host = pairedHost()
        let other = P256.Signing.PrivateKey()
        let changed5 = host.update(grant: try hostGrant(t0 + 10, sender: other.publicKey), device: device.publicKey, now: t0)
        #expect(!changed5)
        let changed6 = host.update(grant: try hostGrant(t0 + 10, purpose: .pair), device: device.publicKey, now: t0)
        #expect(!changed6)
        let stranger = try grant(host: other, sender: device.publicKey, expires: t0 + 10)
        let changed7 = host.update(grant: stranger, device: device.publicKey, now: t0)
        #expect(!changed7)
        let changed8 = host.update(grant: try hostGrant(t0), device: device.publicKey, now: t0)
        #expect(!changed8, "already expired")
        let changed9 = host.update(grant: nil, device: device.publicKey, now: t0)
        #expect(!changed9)
        #expect(host.grant == nil)
    }

    @Test func aLocalOnlyHostsGrantIsntUsed() throws {
        var host = pairedHost()
        host.update(grant: try hostGrant(t0 + 1000), device: device.publicKey, now: t0)
        let off = host.update(localOnly: true)
        #expect(off && host.usableGrant(device: device.publicKey, now: t0) == nil)
        // Kept when stored. Not when the host is paired again, which may be over the internet:
        // the next welcome says.
        let stored = try JSONDecoder().decode(PairedHost.self, from: JSONEncoder().encode(host))
        #expect(stored.localOnly && !host.pairedAgain(as: pairedHost()).localOnly)
        let on = host.update(localOnly: false)
        #expect(on && host.usableGrant(device: device.publicKey, now: t0) != nil)
        let same = host.update(localOnly: false)
        #expect(!same)
    }

    @Test func theDiscoveryKeyGoesByItsEpoch() {
        var host = pairedHost()
        let key = { (byte: UInt8, epoch: UInt64) in DiscoveryKey(key: Data(repeating: byte, count: 32), epoch: epoch) }
        // A key stored without an epoch reads as epoch 0: any key from the host replaces it.
        #expect(host.discoveryEpoch == 0)
        let first = host.update(discoveryKey: key(5, 5))
        #expect(first)
        // A message written before the key was replaced, read after.
        let older = host.update(discoveryKey: key(4, 4))
        #expect(!older)
        let same = host.update(discoveryKey: key(6, 5))
        #expect(!same, "the same epoch is the same key")
        let none = host.update(discoveryKey: nil)
        #expect(!none)
        #expect(host.discoveryKey == key(5, 5).key && host.discoveryEpoch == 5)
        let newer = host.update(discoveryKey: key(6, 6))
        #expect(newer)
        #expect(host.discoveryKey == key(6, 6).key && host.discoveryEpoch == 6)
    }

    @Test func pairingAgainKeepsWhatIsNewer() throws {
        let key = { (byte: UInt8, epoch: UInt64) in DiscoveryKey(key: Data(repeating: byte, count: 32), epoch: epoch) }
        var stored = pairedHost()
        _ = stored.update(discoveryKey: key(7, 7))
        stored.update(grant: try hostGrant(t0 + 5000), device: device.publicKey, now: t0)
        _ = stored.update(reachedAt: "192.0.2.1:7400")
        let answered = try hostGrant(t0 + 1000)
        func answer(_ discovery: DiscoveryKey, at address: String? = "192.0.2.7:7400") -> PairedHost {
            PairedHost(key: hostKey.publicKey, name: "mac 2", boxKey: stored.boxKey, discoveryKey: discovery,
                       lastAddress: address, grant: answered, enrollment: 1_765_600_000_001)
        }
        // A delayed answer: an older key and address. The stored ones stay; the rest is the answer's.
        let delayed = stored.pairedAgain(as: answer(key(3, 3)))
        #expect(delayed.discoveryKey == key(7, 7).key && delayed.discoveryEpoch == 7)
        #expect(delayed.name == "mac 2" && delayed.lastAddress == "192.0.2.7:7400")
        // The grant is the new enrollment's.
        #expect(delayed.grant == answered && delayed.enrollment == 1_765_600_000_001)
        let noAddress = stored.pairedAgain(as: answer(key(3, 3), at: nil))
        #expect(noAddress.lastAddress == "192.0.2.1:7400")
        let newer = stored.pairedAgain(as: answer(key(9, 9)))
        #expect(newer.discoveryKey == key(9, 9).key && newer.discoveryEpoch == 9)
    }

    @Test func theEpochIsStoredWithTheKey() throws {
        var host = pairedHost()
        _ = host.update(discoveryKey: DiscoveryKey(key: Data(repeating: 7, count: 32), epoch: 9))
        let json = try JSONEncoder().encode(host)
        let back = try JSONDecoder().decode(PairedHost.self, from: json)
        #expect(back.discoveryKey == host.discoveryKey && back.discoveryEpoch == 9)
        var object = try #require(try JSONSerialization.jsonObject(with: json) as? [String: Any])
        object["discovery_epoch"] = nil
        let old = try JSONDecoder().decode(PairedHost.self, from: JSONSerialization.data(withJSONObject: object))
        #expect(old.discoveryKey == host.discoveryKey && old.discoveryEpoch == 0)
    }

    @Test func thePairRequestCarriesOnlyTheDevice() throws {
        let request = PairRequest(name: "phone", model: "test", signKey: "k", boxKey: "b", proof: "p")
        let fields = try #require(try JSONSerialization.jsonObject(with: JSONEncoder().encode(request)) as? [String: AnyHashable])
        #expect(fields == [
            "t": "pair", "name": "phone", "model": "test", "sign_key": "k", "box_key": "b", "proof": "p", "rev": 1, "min_rev": 1,
        ])
        let confirm = try JSONSerialization.jsonObject(with: JSONEncoder().encode(PairConfirm(ok: false))) as? [String: AnyHashable]
        #expect(confirm == ["t": "pair.confirm", "ok": false])
    }

    @Test func thePairAnswerCarriesTheMacsGrant() throws {
        let answer = #"{"t":"paired","ok":true,"host":{"id":"x","name":"mac","box_key":"b","grant":{"body":"e30","sig":"AAAA"}}}"#
        let decoded = try JSONDecoder().decode(PairResponse.self, from: Data(answer.utf8))
        #expect(decoded.host?.grant == Signed(body: "e30", sig: "AAAA"))
        // One that can't be read is left out, and the pairing goes on.
        let odd = #"{"t":"paired","ok":true,"host":{"id":"x","name":"mac","box_key":"b","grant":"?"}}"#
        #expect(try JSONDecoder().decode(PairResponse.self, from: Data(odd.utf8)).host?.grant == nil)
    }
}

// MARK: - Sealed messages

@Suite struct SealedMessageTests {
    let deviceKeys = SoftwareDeviceKeys()
    let hostSign = P256.Signing.PrivateKey()
    let hostBox = P256.KeyAgreement.PrivateKey()
    let t0: UInt64 = 1_765_700_000

    func pairedHost() -> PairedHost {
        PairedHost(key: hostSign.publicKey, name: "mac", boxKey: hostBox.publicKey,
                   discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1_765_600_000_000)
    }

    /// Opens a relay `message` as the host does.
    func open(_ text: String, host: PairedHost) throws -> Data {
        let bytes = try Base64URL.decode(text)
        #expect(bytes.prefix(16) == deviceKeys.deviceKeys.id.bytes)
        return try Sealed.open(
            .command, hostID: host.id, deviceID: deviceKeys.deviceKeys.id, sender: deviceKeys.signing.publicKey,
            recipient: hostBox, sealed: Data(bytes.dropFirst(16)))
    }

    @Test func aSealedMessageOpensAtTheHost() throws {
        let host = pairedHost()
        let message = SignalMessage.unpaired(now: t0)
        let text = try SealedMessage.toHost(message, host: host, keys: deviceKeys.deviceKeys)
        let opened = try open(text, host: host)
        // The message as given, with the enrollment it is sealed for.
        #expect(opened == SealedMessage.withEnrollment(message, 1_765_600_000_000))
        let fields = try #require(try JSONSerialization.jsonObject(with: opened) as? [String: Any])
        #expect(fields["t"] as? String == "unpaired" && fields["enrollment"] as? Int64 == 1_765_600_000_000)
        #expect((fields["expires"] as? Int).map(UInt64.init) == t0 + 480)
        #expect(try Base64URL.decode(fields["id"] as! String).count == 16)
    }

    @Test func noEnrollmentNoSealedMessage() throws {
        var data = try JSONEncoder().encode(pairedHost())
        var object = try #require(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        object["enrollment"] = nil
        data = try JSONSerialization.data(withJSONObject: object)
        var host = try JSONDecoder().decode(PairedHost.self, from: data)
        #expect(host.enrollment == nil)
        #expect(throws: SealedMessage.Failure.noEnrollment) {
            try SealedMessage.toHost(Data("{}".utf8), host: host, keys: deviceKeys.deviceKeys)
        }
        let changed = host.update(enrollment: 1_765_600_000_001)
        #expect(changed)
        let same = host.update(enrollment: 1_765_600_000_001)
        let absent = host.update(enrollment: nil)
        #expect(!same && !absent)
        let again = try JSONDecoder().decode(PairedHost.self, from: JSONEncoder().encode(host))
        #expect(again.enrollment == 1_765_600_000_001)
        _ = try SealedMessage.toHost(Data("{}".utf8), host: host, keys: deviceKeys.deviceKeys)
    }

    @Test func theEnrollmentGoesFirstAndTheRestStaysAsItWas() throws {
        #expect(SealedMessage.withEnrollment(Data("{}".utf8), 7) == Data(#"{"enrollment":7}"#.utf8))
        #expect(SealedMessage.withEnrollment(Data(" { } ".utf8), 7) == Data(#" {"enrollment":7 } "#.utf8))
        #expect(SealedMessage.withEnrollment(Data(#"{"n":1.50}"#.utf8), 7) == Data(#"{"enrollment":7,"n":1.50}"#.utf8))
        #expect(SealedMessage.withEnrollment(Data("[1]".utf8), 7) == nil)
        #expect(SealedMessage.withEnrollment(Data("".utf8), 7) == nil)
        #expect(throws: SealedMessage.Failure.notAnObject) {
            try SealedMessage.toHost(Data("[1]".utf8), host: pairedHost(), keys: deviceKeys.deviceKeys)
        }
        #expect(throws: SealedMessage.Failure.notAnObject) {
            try SealedMessage.toHost(Data(#"{"enrollment":1}"#.utf8), host: pairedHost(), keys: deviceKeys.deviceKeys)
        }
    }

    @Test func aMessageTooLargeForTheRelayIsRefused() throws {
        let big = Data(#"{"t":"x","text":""#.utf8) + Data(repeating: 0x61, count: 5000) + Data(#""}"#.utf8)
        #expect(throws: SealedMessage.Failure.tooLarge) {
            try SealedMessage.toHost(big, host: pairedHost(), keys: deviceKeys.deviceKeys)
        }
    }

    @Test func aReplyOpensOnlyWithThePinnedKey() throws {
        let host = pairedHost()
        let payload = Data(#"{"t":"unpaired.ack"}"#.utf8)
        let sealed = try Sealed.seal(
            .push, hostID: host.id, deviceID: deviceKeys.deviceKeys.id, signer: hostSign,
            recipient: deviceKeys.box.publicKey, payload: payload)
        let reply = Base64URL.encode(sealed)
        #expect(try SealedMessage.fromHost(
            reply, hostKey: hostSign.publicKey, deviceID: deviceKeys.deviceKeys.id, box: deviceKeys.box) == payload)
        let other = P256.Signing.PrivateKey()
        #expect(throws: DenreiError.self) {
            try SealedMessage.fromHost(reply, hostKey: other.publicKey, deviceID: deviceKeys.deviceKeys.id, box: deviceKeys.box)
        }
    }

    @Test func unpairingSignalsNameTheirEnrollmentAndAreReadOnce() throws {
        var replay = ReplayGuard()
        let id = Base64URL.encode(Data(repeating: 3, count: 16))
        let unpaired = Data(#"{"t":"unpaired","id":"\#(id)","expires":\#(t0 + 300),"enrollment":1765600000000}"#.utf8)
        #expect(Signal.parse(unpaired, now: t0, replay: &replay) == .unpaired(enrollment: 1_765_600_000_000))
        #expect(Signal.parse(unpaired, now: t0 + 1, replay: &replay) == nil, "replayed")
        let ack = Data(#"{"t":"unpaired.ack","id":"\#(randomMessageID())","expires":\#(t0 + 300),"enrollment":5}"#.utf8)
        #expect(Signal.parse(ack, now: t0, replay: &replay) == .unpairedAck(enrollment: 5))
        // Without the enrollment it names, either is dropped.
        for t in ["unpaired", "unpaired.ack"] {
            let bare = Data(#"{"t":"\#(t)","id":"\#(randomMessageID())","expires":\#(t0 + 300)}"#.utf8)
            #expect(Signal.parse(bare, now: t0, replay: &replay) == nil)
            let text = Data(#"{"t":"\#(t)","id":"\#(randomMessageID())","expires":\#(t0 + 300),"enrollment":"5"}"#.utf8)
            #expect(Signal.parse(text, now: t0, replay: &replay) == nil)
        }
        var fresh = ReplayGuard()
        let expired = Data(#"{"t":"unpaired","id":"\#(randomMessageID())","expires":\#(t0),"enrollment":5}"#.utf8)
        #expect(Signal.parse(expired, now: t0, replay: &fresh) == nil, "expired")
        let tooLate = Data(#"{"t":"unpaired","id":"\#(randomMessageID())","expires":\#(t0 + 1000),"enrollment":5}"#.utf8)
        #expect(Signal.parse(tooLate, now: t0, replay: &fresh) == nil, "expires too late")
        let other = Data(#"{"t":"host.update","id":"\#(randomMessageID())","expires":\#(t0 + 60)}"#.utf8)
        #expect(Signal.parse(other, now: t0, replay: &fresh) == .other("host.update"))
    }
}

@Suite struct ReplayGuardTests {
    @Test func survivesBeingStored() throws {
        let t0: UInt64 = 1_765_700_000
        var guard_ = ReplayGuard()
        let id = Data(repeating: 7, count: 16)
        let check1 = guard_.accept(id: id, expires: t0 + 300, now: t0)
        #expect(check1)
        var stored = try JSONDecoder().decode(ReplayGuard.self, from: JSONEncoder().encode(guard_))
        #expect(stored == guard_)
        let check2 = !stored.accept(id: id, expires: t0 + 300, now: t0 + 10)
        #expect(check2, "a replay after a restart")
        stored.prune(now: t0 + 601)
        #expect(stored.count == 0)
    }
}

// MARK: - The relay client

final class FakeGateway: Sendable {
    struct Answer: Sendable {
        var status: Int
        var body: String
        var headers: [String: String] = [:]
    }

    let requests = Mutex<[URLRequest]>([])
    let answer: Mutex<Answer>

    init(_ answer: Answer) { self.answer = Mutex(answer) }

    var send: RelayClient.Send {
        { request in
            self.requests.withLock { $0.append(request) }
            let a = self.answer.withLock { $0 }
            let response = HTTPURLResponse(url: request.url!, statusCode: a.status, httpVersion: "HTTP/1.1", headerFields: a.headers)!
            return (Data(a.body.utf8), response)
        }
    }

    func lastBody() throws -> [String: Any] {
        let body = try #require(requests.withLock { $0.last?.httpBody })
        return try #require(try JSONSerialization.jsonObject(with: body) as? [String: Any])
    }
}

@Suite struct RelayClientTests {
    let device = P256.Signing.PrivateKey()
    let host = P256.Signing.PrivateKey()

    @Test func checksTheURL() throws {
        #expect(try RelayClient(base: "https://gw.example.com/").base.absoluteString == "https://gw.example.com")
        #expect(try RelayClient(base: "http://127.0.0.1:8787").base.absoluteString == "http://127.0.0.1:8787")
        for bad in ["http://gw.example.com", "https://u:p@gw.example.com", "https://gw.example.com?x=1", "https://gw.example.com#f", "gw", "ftp://gw"] {
            #expect(throws: RelayError.badURL, "\(bad)") { try RelayClient(base: bad) }
        }
    }

    @Test func sendsTheGrantAndASignedRequest() async throws {
        let gateway = FakeGateway(.init(status: 200, body: #"{"reply":"AAEC"}"#))
        let client = try RelayClient(base: "https://gw.example.com", send: gateway.send)
        let g = try grant(host: host, sender: device.publicKey, expires: 1_765_800_000)
        let reply = try await client.send("bWVzc2FnZQ", grant: g, signer: device, now: 1_765_700_000)
        #expect(reply == "AAEC")
        let request = try #require(gateway.requests.withLock { $0.last })
        #expect(request.url?.absoluteString == "https://gw.example.com/v1/relay" && request.httpMethod == "POST")
        #expect(request.timeoutInterval == 20)
        let body = try gateway.lastBody()
        #expect(body["grant"] as? [String: String] == ["body": g.body, "sig": g.sig])
        let r = try #require(body["request"] as? [String: String])
        struct RequestBody: Decodable {
            let v: Int
            let id: String
            let t: UInt64
            let grant: String
            let message: String
        }
        let opened = try Signed(body: r["body"]!, sig: r["sig"]!)
            .open(RequestBody.self, key: device.publicKey, context: RelayContext.request)
        #expect(opened.v == 1 && opened.t == 1_765_700_000 && opened.grant == g.sig && opened.message == "bWVzc2FnZQ")
        #expect(try Base64URL.decode(opened.id).count == 16)

        gateway.answer.withLock { $0 = .init(status: 200, body: #"{"reply":null}"#) }
        #expect(try await client.send("bWVzc2FnZQ", grant: g, signer: device) == nil)
    }

    @Test(arguments: [
        (409, "{}", [:], RelayError.replayed),
        (413, "{}", [:], RelayError.tooLarge),
        (429, #"{"error":"slow down","retry_after":3}"#, ["Retry-After": "9"], RelayError.rateLimited(retryAfter: 3)),
        (429, "{}", ["Retry-After": "9"], RelayError.rateLimited(retryAfter: 9)),
        (429, "{}", [:], RelayError.rateLimited(retryAfter: 60)),
        (503, "{}", [:], RelayError.offline),
        (504, "{}", [:], RelayError.noReply),
        (403, #"{"error":"bad grant"}"#, [:], RelayError.refused(status: 403, message: "bad grant")),
        (200, "not json", [:], RelayError.malformed),
    ] as [(Int, String, [String: String], RelayError)])
    func mapsErrors(status: Int, body: String, headers: [String: String], expected: RelayError) async throws {
        let gateway = FakeGateway(.init(status: status, body: body, headers: headers))
        let client = try RelayClient(base: "https://gw.example.com", send: gateway.send)
        let g = try grant(host: host, sender: device.publicKey, expires: .max)
        await #expect(throws: expected) { try await client.send("bWVzc2FnZQ", grant: g, signer: device) }
    }

    @Test func refusesAMessageOrReplyOverTheLimit() async throws {
        let long = String(repeating: "a", count: RelayMessage.maxReply + 1)
        let gateway = FakeGateway(.init(status: 200, body: #"{"reply":"\#(long)"}"#))
        let client = try RelayClient(base: "https://gw.example.com", send: gateway.send)
        let g = try grant(host: host, sender: device.publicKey, expires: .max)
        await #expect(throws: RelayError.malformed) { try await client.send("bWVzc2FnZQ", grant: g, signer: device) }
        await #expect(throws: RelayError.tooLarge) {
            try await client.send(String(repeating: "a", count: RelayMessage.maxText + 1), grant: g, signer: device)
        }
        #expect(gateway.requests.withLock { $0.count } == 1, "a message over the limit isn't sent")
    }

    @Test func mapsNetworkErrors() async throws {
        let client = try RelayClient(base: "https://gw.example.com") { _ in throw URLError(.timedOut) }
        let g = try grant(host: host, sender: device.publicKey, expires: .max)
        await #expect(throws: RelayError.network("timed out")) { try await client.send("bWVzc2FnZQ", grant: g, signer: device) }
    }
}
