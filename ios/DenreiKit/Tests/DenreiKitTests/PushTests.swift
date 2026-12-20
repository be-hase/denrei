import CryptoKit
import Foundation
import Synchronization
import Testing

@testable import DenreiKit

/// The `push` section of the shared vectors.
struct PushVectors: Decodable {
    struct Challenge: Decodable {
        let app, env, owner, token, topic: String
        let t: UInt64
        let c, input, confirm_message: String
        let confirm_sig: String
    }

    struct Renew: Decodable {
        let message, sig: String
        let t: UInt64
    }

    struct PairPush: Decodable {
        let ticket, secret, `public`: String
    }

    struct Push: Decodable {
        let address: Signed
        let request: Signed
    }

    struct Child: Decodable {
        let app, token, message, sig, binding_json: String
        let t: UInt64
        let parent, binding: Signed
    }

    struct PairOffer: Decodable {
        let attempt, box_key, proof, reply_hash, sign_key, ticket, ticket_hash: String
        let reply: Signed
    }

    let binding: Signed
    let binding_json: String
    let child: Child
    let address: Signed
    let address_json: String
    let pair_address: Signed
    let challenge: Challenge
    let renew: Renew
    let pair_push: PairPush
    let pair_offer: PairOffer
    let push: Push
    let request_json: String

    static let shared: PushVectors = {
        let url = Vectors.repoRoot.appending(path: "protocol/vectors/denrei-1.json")
        struct File: Decodable { let push: PushVectors }
        return try! JSONDecoder().decode(File.self, from: Data(contentsOf: url)).push
    }()
}

@Suite struct PushVectorTests {
    let v = PushVectors.shared
    let host = Vectors.shared.signingKey("host")
    let device = Vectors.shared.signingKey("device")

    func text(_ signed: Signed) throws -> String {
        String(decoding: try Base64URL.decode(signed.body), as: UTF8.self)
    }

    @Test func theBindingReadsAsTheGatewayWroteIt() throws {
        #expect(try text(v.binding) == v.binding_json)
        let b = try v.binding.decode(BindingBody.self)
        #expect(b.app == "mac" && b.env == "sandbox" && b.topic == "example.denrei.mac")
        #expect(b.expires == b.issued + PushLifetime.binding)
        #expect(try b.ownerKey().sec1 == host.publicKey.sec1)
    }

    @Test func aChildBindingIsAskedForAsTheGatewayChecksIt() throws {
        let c = v.child
        let message = try PushBytes.childMessage(parentSig: c.parent.sig, app: c.app, token: c.token, t: c.t)
        #expect(message == Data(hex: c.message))
        let owner = try c.parent.decode(BindingBody.self).ownerKey()
        let sig = try P256.Signing.ECDSASignature(rawRepresentation: Base64URL.decode(c.sig))
        #expect(owner.isValidSignature(sig, for: message))
        #expect(try text(c.binding) == c.binding_json)
        #expect(ChildBinding.fits(c.binding, app: ChildBinding.activity, token: c.token, parent: c.parent))
        #expect(!ChildBinding.fits(c.binding, app: ChildBinding.start, token: c.token, parent: c.parent))
        #expect(!ChildBinding.fits(c.binding, app: c.app, token: "00" + c.token.dropFirst(2), parent: c.parent))
        #expect(!ChildBinding.fits(c.binding, app: c.app, token: c.token, parent: v.binding))
    }

    @Test func addressesOpenWithTheirOwnersKey() throws {
        #expect(try text(v.address) == v.address_json)
        let a = try Address(v.address)
        #expect(a.body.gen == 7 && a.body.purpose == .peer && a.binding.app == "mac")
        #expect(a.signed == v.address && a.body.binding == v.binding)
        #expect(try a.senderKey().sec1 == device.publicKey.sec1)
        #expect(a.fits(owner: host.publicKey, sender: device.publicKey, app: "mac", now: a.binding.issued))
        #expect(!a.fits(owner: device.publicKey, sender: device.publicKey, app: "mac", now: a.binding.issued))
        #expect(!a.valid(at: a.body.expires))

        // Signed by anyone else, it doesn't open.
        let forged = Signed(
            body: v.address.body,
            sig: Base64URL.encode(try device.sign(v.address.signedBytes(PushContext.address))))
        #expect(throws: DenreiError.badSignature) { try Address(forged) }
    }

    @Test func thePairOfferProofIsRecomputed() throws {
        let o = v.pair_offer
        let ticket = try #require(Data(hex: o.ticket))
        #expect(Data(SHA256.hash(data: ticket)) == Data(hex: o.ticket_hash))
        #expect(Data(SHA256.hash(data: Data((o.reply.body + "." + o.reply.sig).utf8))) == Data(hex: o.reply_hash))
        let proof = SignalMessage.pairOfferProof(
            ticket: ticket, attempt: try #require(Data(hex: o.attempt)), signKey: try #require(Data(hex: o.sign_key)),
            boxKey: try #require(Data(hex: o.box_key)), reply: o.reply)
        #expect(proof == Data(hex: o.proof))
    }

    @Test func thePairingAddressNamesThePairPushKey() throws {
        let ticket = try #require(Data(hex: v.pair_push.ticket))
        let key = PushBytes.pairPushKey(ticket: ticket)
        #expect(key.rawRepresentation == Data(hex: v.pair_push.secret))
        #expect(key.publicKey.sec1 == Data(hex: v.pair_push.public))
        let a = try Address(v.pair_address)
        #expect(a.body.purpose == .pair && a.body.gen == 8)
        #expect(try a.senderKey().sec1 == key.publicKey.sec1)
        // A pairing link carries it as body.sig.
        #expect(try Signed(dotted: v.pair_address.dotted) == v.pair_address)
    }

    @Test func requestsAreSignedBySender() throws {
        #expect(try text(v.push.request) == v.request_json)
        let r = try v.push.request.open(RequestBody.self, key: device.publicKey, context: PushContext.request)
        #expect(r.addressSig == v.address.sig && r.kind == "sealed" && r.urgent == true)
        #expect(v.push.address == v.address)

        // Signed here, the same request reads the same, byte for byte, and verifies.
        var mine = RequestBody(
            id: r.id, kind: r.kind, urgent: r.urgent, from: r.from, expires: r.expires, payload: r.payload)
        let body = try PushBody(sender: device, address: v.address, request: mine)
        #expect(body.request.body == v.push.request.body)
        mine.addressSig = v.address.sig
        #expect(try body.request.open(RequestBody.self, key: device.publicKey, context: PushContext.request) == mine)
        let outer = try JSONSerialization.jsonObject(with: body.jsonData) as? [String: [String: String]]
        #expect(outer?["address"]?["sig"] == v.address.sig && outer?["request"]?["body"] == body.request.body)
    }

    @Test func anAddressIssuedHereReadsLikeTheDaemons() throws {
        let issued = try Address.issue(
            owner: host, binding: v.binding, sender: device.publicKey, purpose: .peer, gen: 7, expires: 1_768_292_000)
        #expect(issued.body == v.address.body)
        #expect(try Address(issued).body.gen == 7)
        // Capped by the binding, and only with the owner's own binding.
        let late = try Address(try Address.issue(
            owner: host, binding: v.binding, sender: device.publicKey, purpose: .peer, gen: 8, expires: .max))
        #expect(late.body.expires == late.binding.expires)
        #expect(throws: DenreiError.malformed("binding of another owner")) {
            try Address.issue(owner: device, binding: v.binding, sender: host.publicKey, purpose: .peer, gen: 1, expires: 1)
        }
    }

    @Test func bindMessages() throws {
        let ch = v.challenge
        var input = Data("denrei-bind/1".utf8)
        for x in [ch.env, ch.topic, ch.token, ch.app, ch.owner] { input += try PushBytes.lp(x) }
        input += PushBytes.u64(ch.t)
        #expect(input == Data(hex: ch.input))

        let c = try #require(Data(hex: ch.c))
        let confirm = PushBytes.confirmMessage(c)
        #expect(confirm == Data(hex: ch.confirm_message))
        try host.publicKey.verify(Base64URL.decode(ch.confirm_sig), over: confirm)

        let renew = try PushBytes.renewMessage(bindingSig: v.binding.sig, t: v.renew.t)
        #expect(renew == Data(hex: v.renew.message))
        try host.publicKey.verify(Base64URL.decode(v.renew.sig), over: renew)
        let mine = try GatewayClient.renewal(of: v.binding, t: v.renew.t, signer: host)
        try host.publicKey.verify(Base64URL.decode(mine.sig), over: renew)
    }

    @Test func jsonTextEscapesAsSerdeDoes() {
        let text = JSONText.object([("a", .string("q\"\\/\n\u{01}é")), ("b", .uint(.max)), ("c", .bool(false))])
        #expect(text.serialized == #"{"a":"q\"\\/\n\u0001é","b":18446744073709551615,"c":false}"#)
    }
}

// MARK: - The device's side

/// A binding the gateway would issue for this device's token (its signature isn't checked).
func binding(owner: P256.Signing.PublicKey, token: String = String(repeating: "ab", count: 32), app: String = "ios",
             env: String = "sandbox", topic: String = "com.example.denrei", issued: UInt64, expires: UInt64? = nil) -> Signed {
    let body = JSONText.object([
        ("v", .int(1)), ("token", .string(token)), ("app", .string(app)), ("env", .string(env)),
        ("topic", .string(topic)), ("owner", .string(Base64URL.encode(owner.sec1))), ("issued", .uint(issued)),
        ("expires", .uint(expires ?? issued + PushLifetime.binding)),
    ])
    return Signed(body: Base64URL.encode(Data(body.serialized.utf8)), sig: Base64URL.encode(Data(count: 64)))
}

@Suite struct PushRegistrationTests {
    let device = P256.Signing.PrivateKey()
    let host = P256.Signing.PrivateKey()
    let token = String(repeating: "ab", count: 32)
    let t0: UInt64 = 1_765_700_000
    let gw = "https://gateway.example.test"

    func registered() -> PushRegistration {
        var r = PushRegistration(env: "sandbox", topic: "com.example.denrei")
        _ = r.set(token: token, env: "sandbox", topic: "com.example.denrei", gateway: gw)
        return r
    }

    @Test func bindsANewTokenAndRenewsNearTheEnd() throws {
        var r = PushRegistration(env: "sandbox", topic: "com.example.denrei")
        #expect(!r.needsBinding(owner: device.publicKey, now: t0), "no token yet")
        let check1 = r.set(token: token, env: "sandbox", topic: "com.example.denrei", gateway: gw)
        #expect(check1)
        let check2 = !r.set(token: token, env: "sandbox", topic: "com.example.denrei", gateway: gw)
        #expect(check2)
        #expect(r.needsBinding(owner: device.publicKey, now: t0))
        try r.accept(binding: binding(owner: device.publicKey, issued: t0), owner: device.publicKey, now: t0)
        #expect(!r.needsBinding(owner: device.publicKey, now: t0))
        let end = t0 + PushLifetime.binding
        #expect(!r.needsBinding(owner: device.publicKey, now: end - PushLifetime.renewBefore))
        #expect(r.needsBinding(owner: device.publicKey, now: end - PushLifetime.renewBefore + 1))
        // A new token makes the binding useless.
        _ = r.set(token: String(repeating: "cd", count: 32), env: "sandbox", topic: "com.example.denrei", gateway: gw)
        #expect(r.currentBinding(owner: device.publicKey, now: t0) == nil)
        #expect(r.needsBinding(owner: device.publicKey, now: t0))
    }

    @Test func pushToStartHasItsOwnBindingAndAddresses() throws {
        var r = registered()
        let parent = binding(owner: device.publicKey, issued: t0)
        try r.accept(binding: parent, owner: device.publicKey, now: t0)
        #expect(!r.needsStartBinding(owner: device.publicKey, now: t0), "no push-to-start token yet")
        let startToken = String(repeating: "5e", count: 32)
        let first = r.set(startToken: startToken), second = r.set(startToken: startToken)
        #expect(first && !second)
        #expect(r.needsStartBinding(owner: device.publicKey, now: t0))
        #expect(try r.startAddress(for: host.publicKey, signer: device, now: t0) == nil)
        // Only a child binding of this token, under the current binding, is taken.
        #expect(throws: DenreiError.self) {
            try r.accept(startBinding: binding(owner: device.publicKey, token: startToken, app: "ios-liveactivity", issued: t0),
                         owner: device.publicKey, now: t0)
        }
        #expect(throws: DenreiError.self) {
            try r.accept(startBinding: binding(owner: device.publicKey, app: "ios-start", issued: t0),
                         owner: device.publicKey, now: t0)
        }
        let child = binding(owner: device.publicKey, token: startToken, app: "ios-start", issued: t0)
        try r.accept(startBinding: child, owner: device.publicKey, now: t0)
        #expect(!r.needsStartBinding(owner: device.publicKey, now: t0))

        // Its addresses take generations from the same counter as the app's.
        let (app, _) = try #require(try r.address(for: host.publicKey, signer: device, now: t0))
        let (start, fresh) = try #require(try r.startAddress(for: host.publicKey, signer: device, now: t0))
        #expect(fresh && start.gen == app.gen + 1)
        #expect(try Address(start.address).binding.app == "ios-start")
        #expect(r.pendingStart(for: KeyID(publicKey: host.publicKey), owner: device.publicKey, now: t0) == start)
        let acked = r.acknowledged(host: KeyID(publicKey: host.publicKey), slot: "ios-start", gen: start.gen)
        #expect(acked)
        #expect(r.pendingStart(for: KeyID(publicKey: host.publicKey), owner: device.publicKey, now: t0) == nil)
        #expect(r.pending(for: KeyID(publicKey: host.publicKey), owner: device.publicKey, now: t0) == app)
        let (again, anew) = try #require(try r.startAddress(for: host.publicKey, signer: device, now: t0))
        #expect(!anew && again == r.startIssued[KeyID(publicKey: host.publicKey).text])

        // A Live Activity's address: the next generation.
        let activity = binding(owner: device.publicKey, token: "77", app: "ios-liveactivity", issued: t0)
        let issued = try r.childAddress(binding: activity, for: host.publicKey, signer: device, now: t0)
        #expect(issued.gen == start.gen + 1 && r.generation == issued.gen)

        // Stored and read back.
        let read = try JSONDecoder().decode(PushRegistration.self, from: JSONEncoder().encode(r))
        #expect(read == r)
        // The parent renewed: ask again.
        let renewed = Signed(body: binding(owner: device.publicKey, issued: t0 + 10).body, sig: Base64URL.encode(Data(repeating: 1, count: 64)))
        try r.accept(binding: renewed, owner: device.publicKey, now: t0 + 10)
        #expect(r.needsStartBinding(owner: device.publicKey, now: t0 + 10))
        // A new token too.
        try r.accept(startBinding: child, owner: device.publicKey, now: t0 + 10)
        #expect(!r.needsStartBinding(owner: device.publicKey, now: t0 + 10))
        let changed = r.set(startToken: "00")
        #expect(changed)
        #expect(r.needsStartBinding(owner: device.publicKey, now: t0 + 10))
        r.forget(host: KeyID(publicKey: host.publicKey))
        #expect(r.startIssued.isEmpty)
        // Older stored registrations read without any of it.
        let old = try JSONDecoder().decode(PushRegistration.self, from: Data(#"{"env":"sandbox","topic":"t","generation":3,"issued":{}}"#.utf8))
        #expect(old.startToken == nil && old.startIssued.isEmpty)
    }

    @Test func aPairingReplyAddressIsShortLivedAndNotKept() throws {
        var r = registered()
        try r.accept(binding: binding(owner: device.publicKey, issued: t0), owner: device.publicKey, now: t0)
        let reply = try #require(try r.replyAddress(for: host.publicKey, signer: device, now: t0))
        let body = try Address(reply).body
        #expect(body.expires == t0 + 600 && body.gen == 1 && r.generation == 1)
        // Not the host's issued address: the usual one comes once paired, of a later generation.
        #expect(r.issued.isEmpty)
        let (usual, fresh) = try #require(try r.address(for: host.publicKey, signer: device, now: t0 + 5))
        #expect(fresh && usual.gen == 2 && usual.expires == t0 + 5 + PushLifetime.address)
        // None without a binding.
        var unbound = registered()
        #expect(try unbound.replyAddress(for: host.publicKey, signer: device, now: t0) == nil)
    }

    @Test func aBindingFromAnotherGatewayIsNone() throws {
        var r = registered()
        try r.accept(binding: binding(owner: device.publicKey, issued: t0), owner: device.publicKey, now: t0)
        #expect(r.currentBinding(owner: device.publicKey, now: t0) != nil)
        // The gateway moved: its binding can't be checked there, so a fresh one is needed.
        let moved = r.set(token: token, env: "sandbox", topic: "com.example.denrei", gateway: "https://other.example.test")
        #expect(moved)
        #expect(r.currentBinding(owner: device.publicKey, now: t0) == nil)
        #expect(r.needsBinding(owner: device.publicKey, now: t0))
        #expect(try r.address(for: host.publicKey, signer: device, now: t0) == nil)
        // One from the new gateway counts.
        try r.accept(binding: binding(owner: device.publicKey, issued: t0), owner: device.publicKey, now: t0)
        #expect(r.bindingGateway == "https://other.example.test")
        #expect(r.currentBinding(owner: device.publicKey, now: t0) != nil)
        // Without a gateway, there is no binding.
        _ = r.set(token: token, env: "sandbox", topic: "com.example.denrei", gateway: nil)
        #expect(r.currentBinding(owner: device.publicKey, now: t0) == nil)
        #expect(throws: DenreiError.self) {
            try r.accept(binding: binding(owner: device.publicKey, issued: t0), owner: device.publicKey, now: t0)
        }
    }

    @Test func aRefusedBindingIsDropped() throws {
        var r = registered()
        try r.accept(binding: binding(owner: device.publicKey, issued: t0), owner: device.publicKey, now: t0)
        r.dropBinding()
        #expect(r.binding == nil && r.currentBinding(owner: device.publicKey, now: t0) == nil)
        #expect(r.needsBinding(owner: device.publicKey, now: t0))
    }

    @Test func storedWithoutTheGatewayOfItsBindingItNeedsANewOne() throws {
        var r = registered()
        try r.accept(binding: binding(owner: device.publicKey, issued: t0), owner: device.publicKey, now: t0)
        var json = try #require(try JSONSerialization.jsonObject(with: JSONEncoder().encode(r)) as? [String: Any])
        #expect(json["binding_gateway"] as? String == gw)
        json["binding_gateway"] = nil
        let old = try JSONDecoder().decode(PushRegistration.self, from: JSONSerialization.data(withJSONObject: json))
        #expect(old.currentBinding(owner: device.publicKey, now: t0) == nil)
    }

    @Test func refusesBindingsForAnotherTokenAppOrOwner() {
        var r = registered()
        for bad in [
            binding(owner: device.publicKey, token: String(repeating: "cd", count: 32), issued: t0),
            binding(owner: device.publicKey, app: "mac", issued: t0),
            binding(owner: host.publicKey, issued: t0),
            binding(owner: device.publicKey, env: "production", issued: t0),
            binding(owner: device.publicKey, issued: t0 + 3600),
            binding(owner: device.publicKey, issued: t0, expires: t0 + PushLifetime.binding + 1),
        ] {
            #expect(throws: DenreiError.self) { try r.accept(binding: bad, owner: device.publicKey, now: t0) }
        }
        #expect(r.binding == nil)
    }

    @Test func issuesAddressesForTheHostAndReissuesThem() throws {
        var r = registered()
        #expect(try r.address(for: host.publicKey, signer: device, now: t0) == nil, "no binding")
        try r.accept(binding: binding(owner: device.publicKey, issued: t0), owner: device.publicKey, now: t0)
        let first = try #require(try r.address(for: host.publicKey, signer: device, now: t0))
        #expect(first.fresh && first.issued.gen == 1 && first.issued.pending)
        let a = try Address(first.issued.address)
        #expect(a.fits(owner: device.publicKey, sender: host.publicKey, app: "ios", now: t0))
        #expect(a.body.expires == t0 + PushLifetime.address, "30 days, well within the binding's 400")
        #expect(PushLifetime.address == 30 * 86_400)

        // The same one while it lasts; a new one when the binding has been renewed.
        let again = try #require(try r.address(for: host.publicKey, signer: device, now: t0 + 86_400))
        #expect(!again.fresh && again.issued == first.issued)
        let hostID = KeyID(publicKey: host.publicKey)
        #expect(r.pending(for: hostID, owner: device.publicKey, now: t0)?.gen == 1)
        let check3 = !r.acknowledged(host: hostID, slot: "ios", gen: 2)
        #expect(check3, "never issued")
        let check4 = !r.acknowledged(host: hostID, slot: "mac", gen: 1)
        #expect(check4, "another slot")
        let check5 = r.acknowledged(host: hostID, slot: "ios", gen: 1)
        #expect(check5)
        #expect(r.pending(for: hostID, owner: device.publicKey, now: t0) == nil)

        let later = t0 + 300 * 86_400
        try r.accept(binding: binding(owner: device.publicKey, issued: later), owner: device.publicKey, now: later)
        let renewed = try #require(try r.address(for: host.publicKey, signer: device, now: later))
        #expect(renewed.fresh && renewed.issued.gen == 2 && renewed.issued.acked == 1)
        #expect(r.pending(for: hostID, owner: device.publicKey, now: later)?.gen == 2)
    }

    @Test func reissuesWhenAThirdOfTheLifetimeIsLeft() throws {
        var r = registered()
        try r.accept(binding: binding(owner: device.publicKey, issued: t0), owner: device.publicKey, now: t0)
        _ = try r.address(for: host.publicKey, signer: device, now: t0)
        let life = PushLifetime.address
        let due = t0 + life - life / 3
        #expect(try r.address(for: host.publicKey, signer: device, now: due)?.fresh == false)
        let renewed = try #require(try r.address(for: host.publicKey, signer: device, now: due + 1))
        #expect(renewed.fresh && renewed.issued.gen == 2 && renewed.issued.expires == due + 1 + life)
    }

    @Test func aBindingThatEndsFirstCapsTheAddress() throws {
        var r = registered()
        // A binding with 25 days left: the address ends with it.
        let ending = t0 + 25 * 86_400
        try r.accept(binding: binding(owner: device.publicKey, issued: ending - PushLifetime.binding),
                     owner: device.publicKey, now: t0)
        let first = try #require(try r.address(for: host.publicKey, signer: device, now: t0))
        #expect(first.issued.expires == ending)
        // A third of it left, but a new one wouldn't last longer.
        let late = t0 + 17 * 86_400 + 1
        #expect(try r.address(for: host.publicKey, signer: device, now: late)?.fresh == false)
        try r.accept(binding: binding(owner: device.publicKey, issued: late), owner: device.publicKey, now: late)
        #expect(try r.address(for: host.publicKey, signer: device, now: late)?.issued.expires == late + PushLifetime.address)
    }

    @Test func pushToStartAndActivityAddressesLastThirtyDaysToo() throws {
        var r = registered()
        try r.accept(binding: binding(owner: device.publicKey, issued: t0), owner: device.publicKey, now: t0)
        let startToken = String(repeating: "5e", count: 32)
        _ = r.set(startToken: startToken)
        try r.accept(startBinding: binding(owner: device.publicKey, token: startToken, app: "ios-start", issued: t0),
                     owner: device.publicKey, now: t0)
        let start = try #require(try r.startAddress(for: host.publicKey, signer: device, now: t0))
        #expect(start.issued.expires == t0 + PushLifetime.address)
        #expect(try Address(start.issued.address).body.expires == t0 + PushLifetime.address)
        let activity = binding(owner: device.publicKey, token: "77", app: "ios-liveactivity", issued: t0)
        let issued = try r.childAddress(binding: activity, for: host.publicKey, signer: device, now: t0)
        #expect(issued.expires == t0 + PushLifetime.address)
    }

    /// A registration as an earlier version stored it: an address for the host that lasts
    /// as long as the binding.
    func withLongLivedAddress(issuedAt: UInt64) throws -> PushRegistration {
        var r = registered()
        let b = binding(owner: device.publicKey, issued: issuedAt)
        try r.accept(binding: b, owner: device.publicKey, now: issuedAt)
        _ = try r.address(for: host.publicKey, signer: device, now: issuedAt)
        let expires = issuedAt + PushLifetime.binding
        let address = try Address.issue(owner: device, binding: b, sender: host.publicKey, purpose: .peer, gen: 1, expires: expires)
        var json = try #require(try JSONSerialization.jsonObject(with: JSONEncoder().encode(r)) as? [String: Any])
        var issued = try #require(json["issued"] as? [String: [String: Any]])
        let id = KeyID(publicKey: host.publicKey).text
        issued[id]?["expires"] = expires
        issued[id]?["address"] = ["body": address.body, "sig": address.sig]
        issued[id]?["acked"] = 1
        json["issued"] = issued
        return try JSONDecoder().decode(PushRegistration.self, from: JSONSerialization.data(withJSONObject: json))
    }

    @Test func anAddressThatOutlastsANewOneIsReplacedAtOnce() throws {
        var r = try withLongLivedAddress(issuedAt: t0)
        let id = KeyID(publicKey: host.publicKey)
        #expect(r.issued[id.text]?.expires == t0 + PushLifetime.binding)
        #expect(r.pending(for: id, owner: device.publicKey, now: t0) == nil, "acknowledged")
        // At the next chance, though most of its 400 days are left.
        let now = t0 + 86_400
        let renewed = try #require(try r.address(for: host.publicKey, signer: device, now: now))
        #expect(renewed.fresh && renewed.issued.gen == 2 && renewed.issued.expires == now + PushLifetime.address)
        #expect(r.pending(for: id, owner: device.publicKey, now: now)?.gen == 2)
        // Then it is kept.
        #expect(try r.address(for: host.publicKey, signer: device, now: now + 3600)?.fresh == false)
    }

    @Test func renewsToOutlastTheHostsAddress() throws {
        var r = registered()
        try r.accept(binding: binding(owner: device.publicKey, issued: t0), owner: device.publicKey, now: t0)
        let life = PushLifetime.address
        _ = try r.address(for: host.publicKey, signer: device, now: t0)
        // The host's address ends first, or about when this device's own does: kept.
        #expect(try r.address(for: host.publicKey, signer: device, now: t0 + 86_400, hostExpires: t0 + life)?.fresh == false)
        // Within a day of the last one: kept, whatever the host's says (its clock may be ahead).
        #expect(try r.address(for: host.publicKey, signer: device, now: t0 + 3600, hostExpires: t0 + 3600 + life)?.fresh == false)
        // The host renewed its own five days in: this device's would end first, so it renews too.
        let now = t0 + 5 * 86_400
        let renewed = try #require(try r.address(for: host.publicKey, signer: device, now: now, hostExpires: now + life))
        #expect(renewed.fresh && renewed.issued.expires == now + life)
        // The same host address again: kept, also with the host's clock a little ahead.
        #expect(try r.address(for: host.publicKey, signer: device, now: now + 60, hostExpires: now + life + 600)?.fresh == false)
        #expect(try r.address(for: host.publicKey, signer: device, now: now + 86_400, hostExpires: now + life)?.fresh == false)
    }

    @Test func saysWhenAnAddressIsDue() throws {
        var r = registered()
        try r.accept(binding: binding(owner: device.publicKey, issued: t0), owner: device.publicKey, now: t0)
        #expect(!r.renewalDue(owner: device.publicKey, now: t0), "none issued")
        _ = try r.address(for: host.publicKey, signer: device, now: t0)
        let due = t0 + PushLifetime.address - PushLifetime.address / 3
        #expect(!r.renewalDue(owner: device.publicKey, now: due))
        #expect(r.renewalDue(owner: device.publicKey, now: due + 1))
        // A renewed binding makes every address due.
        let renewed = Signed(body: binding(owner: device.publicKey, issued: t0 + 60).body,
                             sig: Base64URL.encode(Data(repeating: 1, count: 64)))
        try r.accept(binding: renewed, owner: device.publicKey, now: t0 + 60)
        #expect(r.renewalDue(owner: device.publicKey, now: t0 + 60))
        // And one that outlasts a new one.
        #expect(try withLongLivedAddress(issuedAt: t0).renewalDue(owner: device.publicKey, now: t0 + 60))
    }

    @Test func aForgottenHostGetsNoAddressAnyMore() throws {
        var r = registered()
        try r.accept(binding: binding(owner: device.publicKey, issued: t0), owner: device.publicKey, now: t0)
        let startToken = String(repeating: "5e", count: 32)
        _ = r.set(startToken: startToken)
        try r.accept(startBinding: binding(owner: device.publicKey, token: startToken, app: "ios-start", issued: t0),
                     owner: device.publicKey, now: t0)
        let id = KeyID(publicKey: host.publicKey)
        _ = try r.address(for: host.publicKey, signer: device, now: t0)
        _ = try r.startAddress(for: host.publicKey, signer: device, now: t0)
        #expect(r.pending(for: id, owner: device.publicKey, now: t0) != nil)
        #expect(r.pendingStart(for: id, owner: device.publicKey, now: t0) != nil)
        r.forget(host: id)
        // Nothing is left to send it; what it holds lapses within 30 days.
        #expect(r.issued.isEmpty && r.startIssued.isEmpty)
        #expect(r.pending(for: id, owner: device.publicKey, now: t0) == nil)
        #expect(r.pendingStart(for: id, owner: device.publicKey, now: t0) == nil)
        // Not even after the time a held address would have been renewed: a pending one
        // appears only when the app issues one, which it does for paired hosts only.
        #expect(r.pending(for: id, owner: device.publicKey, now: t0 + 25 * 86_400) == nil)
    }

    @Test func readsTheAcknowledgementsOfAResult() throws {
        let json = #"{"t":"result","id":"1","ok":true,"data":{"acks":[{"slot":"ios","gen":3},{"slot":"x"}]}}"#
        guard case .result(let r) = try ServerMessage(json: Data(json.utf8)) else { Issue.record("result"); return }
        #expect(r.addressAcks.map(\.slot) == ["ios"] && r.addressAcks.map(\.gen) == [3])
    }
}

@Suite struct HostPushTests {
    let device = P256.Signing.PrivateKey()
    let hostKey = P256.Signing.PrivateKey()
    let t0: UInt64 = 1_765_700_000

    func pairedHost() -> PairedHost {
        var host = PairedHost(key: hostKey.publicKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                              discoveryKey: nil, enrollment: 1_765_600_000_000)
        host.restore(discoveryKey: Data(repeating: 1, count: 32), epoch: 0)
        return host
    }

    func hostAddress(gen: UInt64, sender: P256.Signing.PublicKey? = nil, app: String = "mac") throws -> Signed {
        let b = binding(owner: hostKey.publicKey, app: app, topic: "com.example.denrei.mac", issued: t0)
        return try Address.issue(
            owner: hostKey, binding: b, sender: sender ?? device.publicKey, purpose: .peer, gen: gen, expires: t0 + 30 * 86_400)
    }

    @Test func keepsTheHighestGeneration() throws {
        var host = pairedHost()
        let check6 = host.update(hostPush: try hostAddress(gen: 5), device: device.publicKey, now: t0) == .new(gen: 5)
        #expect(check6)
        let check7 = host.update(hostPush: try hostAddress(gen: 5), device: device.publicKey, now: t0) == .same(gen: 5)
        #expect(check7)
        let check8 = host.update(hostPush: try hostAddress(gen: 4), device: device.publicKey, now: t0) == .ignored
        #expect(check8)
        #expect(host.hostPushGen == 5)
        let check9 = host.update(hostPush: try hostAddress(gen: 6), device: device.publicKey, now: t0) == .new(gen: 6)
        #expect(check9)
        #expect(host.usableHostPush(device: device.publicKey, now: t0)?.body.gen == 6)
    }

    @Test func aLocalOnlyHostsAddressIsntUsed() throws {
        var host = pairedHost()
        _ = host.update(hostPush: try hostAddress(gen: 5), device: device.publicKey, now: t0)
        let off = host.update(localOnly: true)
        #expect(off && host.usableHostPush(device: device.publicKey, now: t0) == nil)
        // Kept when stored, and when the host is paired again: the pairing answer doesn't say.
        let stored = try JSONDecoder().decode(PairedHost.self, from: JSONEncoder().encode(host))
        #expect(stored.localOnly && host.pairedAgain(as: pairedHost()).localOnly)
        let on = host.update(localOnly: false)
        #expect(on && host.usableHostPush(device: device.publicKey, now: t0)?.body.gen == 5)
        let same = host.update(localOnly: false)
        #expect(!same)
    }

    @Test func theDiscoveryKeyGoesByItsEpochNotTheAddress() throws {
        var host = pairedHost()
        let key = { (byte: UInt8, epoch: UInt64) in DiscoveryKey(key: Data(repeating: byte, count: 32), epoch: epoch) }
        // A key stored without an epoch reads as epoch 0: any key from the host replaces it.
        #expect(host.discoveryEpoch == 0)
        let check1 = host.update(hostAddress: try hostAddress(gen: 5), discoveryKey: key(2, 2), device: device.publicKey, now: t0)
        #expect(check1 == (.new(gen: 5), true) && host.discoveryKey == key(2, 2).key && host.discoveryEpoch == 2)
        // A newer address with an older key: the address is kept, the key isn't.
        let check2 = host.update(hostAddress: try hostAddress(gen: 6), discoveryKey: key(1, 1), device: device.publicKey, now: t0)
        #expect(check2 == (.new(gen: 6), true) && host.discoveryKey == key(2, 2).key)
        // The very address held, with an older key: still not.
        let held = try #require(host.hostPush)
        let check3 = host.update(hostAddress: held, discoveryKey: key(1, 1), device: device.publicKey, now: t0)
        #expect(check3 == (.same(gen: 6), false) && host.discoveryKey == key(2, 2).key)
        // An older address with a newer key: the key is kept, the address isn't.
        let check4 = host.update(hostAddress: try hostAddress(gen: 4), discoveryKey: key(3, 3), device: device.publicKey, now: t0)
        #expect(check4 == (.ignored, true) && host.discoveryKey == key(3, 3).key && host.hostPushGen == 6)
        // The same epoch is the same key: nothing changes.
        let check5 = host.update(hostAddress: held, discoveryKey: key(4, 3), device: device.publicKey, now: t0)
        #expect(check5 == (.same(gen: 6), false) && host.discoveryKey == key(3, 3).key)
        // Without a key, only the address.
        let check6 = host.update(hostAddress: try hostAddress(gen: 7), discoveryKey: nil, device: device.publicKey, now: t0)
        #expect(check6 == (.new(gen: 7), true) && host.discoveryEpoch == 3)
    }

    @Test func aKeyOnlyMessageDoesntRollTheDiscoveryKeyBack() {
        var host = pairedHost()
        let key = { (byte: UInt8, epoch: UInt64) in DiscoveryKey(key: Data(repeating: byte, count: 32), epoch: epoch) }
        let first = host.update(discoveryKey: key(5, 5))
        #expect(first)
        // A key-only message written before the key was replaced, read after.
        let older = host.update(discoveryKey: key(4, 4))
        #expect(!older)
        let same = host.update(discoveryKey: key(5, 5))
        #expect(!same, "the same one")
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
        _ = stored.update(hostPush: try hostAddress(gen: 6), device: device.publicKey, now: t0)
        _ = stored.update(reachedAt: "192.0.2.1:7400")
        func answer(_ discovery: DiscoveryKey, gen: UInt64?, at address: String? = "192.0.2.7:7400") throws -> PairedHost {
            var host = PairedHost(key: hostKey.publicKey, name: "mac 2", boxKey: stored.boxKey, discoveryKey: discovery,
                                  lastAddress: address, enrollment: 1_765_600_000_000)
            if let gen { _ = host.update(hostPush: try hostAddress(gen: gen), device: device.publicKey, now: t0) }
            return host
        }
        // A delayed answer: older key and address. The stored ones stay; the rest is the answer's.
        let delayed = stored.pairedAgain(as: try answer(key(3, 3), gen: 4))
        #expect(delayed.discoveryKey == key(7, 7).key && delayed.discoveryEpoch == 7 && delayed.hostPushGen == 6)
        #expect(delayed.name == "mac 2" && delayed.lastAddress == "192.0.2.7:7400")
        let noAddress = stored.pairedAgain(as: try answer(key(3, 3), gen: nil, at: nil))
        #expect(noAddress.hostPush == stored.hostPush && noAddress.lastAddress == "192.0.2.1:7400")
        // A tie keeps the stored key, and the stored address with what is known about it.
        #expect(stored.hostPushGone(sig: try #require(stored.hostPush).sig))
        let tie = stored.pairedAgain(as: try answer(key(8, 7), gen: 6))
        #expect(tie.discoveryKey == key(7, 7).key && tie.hostPush == stored.hostPush && tie.hostPushGone)
        // A newer answer replaces both.
        let newer = stored.pairedAgain(as: try answer(key(9, 9), gen: 8))
        #expect(newer.discoveryKey == key(9, 9).key && newer.discoveryEpoch == 9 && newer.hostPushGen == 8)
        #expect(!newer.hostPushGone)
    }

    @Test func theEpochIsStoredWithTheKey() throws {
        var host = pairedHost()
        _ = host.update(discoveryKey: DiscoveryKey(key: Data(repeating: 7, count: 32), epoch: 9))
        let json = try JSONEncoder().encode(host)
        let back = try JSONDecoder().decode(PairedHost.self, from: json)
        #expect(back.discoveryKey == host.discoveryKey && back.discoveryEpoch == 9)
        // One stored before epochs were kept: epoch 0.
        var object = try #require(try JSONSerialization.jsonObject(with: json) as? [String: Any])
        object["discovery_epoch"] = nil
        let old = try JSONDecoder().decode(PairedHost.self, from: JSONSerialization.data(withJSONObject: object))
        #expect(old.discoveryKey == host.discoveryKey && old.discoveryEpoch == 0)
    }

    @Test func thePairRequestCarriesNoAddresses() throws {
        let request = PairRequest(name: "phone", model: "test", signKey: "k", boxKey: "b", proof: "p")
        let fields = try #require(try JSONSerialization.jsonObject(with: JSONEncoder().encode(request)) as? [String: AnyHashable])
        // They go to the host only once it is paired, as to any host.
        #expect(fields == [
            "t": "pair", "name": "phone", "model": "test", "sign_key": "k", "box_key": "b", "proof": "p", "rev": 1, "min_rev": 1,
        ])
        let confirm = try JSONSerialization.jsonObject(with: JSONEncoder().encode(PairConfirm(ok: false))) as? [String: AnyHashable]
        #expect(confirm == ["t": "pair.confirm", "ok": false])
    }

    @Test func thePairAnswerCarriesTheMacsAddress() throws {
        let answer = #"{"t":"paired","ok":true,"host":{"id":"x","name":"mac","box_key":"b","push":{"body":"e30","sig":"AAAA"}}}"#
        let decoded = try JSONDecoder().decode(PairResponse.self, from: Data(answer.utf8))
        #expect(decoded.host?.push == Signed(body: "e30", sig: "AAAA"))
        // One that can't be read is left out, and the pairing goes on.
        let odd = #"{"t":"paired","ok":true,"host":{"id":"x","name":"mac","box_key":"b","push":"?"}}"#
        #expect(try JSONDecoder().decode(PairResponse.self, from: Data(odd.utf8)).host?.push == nil)
    }

    @Test func ignoresAddressesThatArentTheHostsOwnForThisDevice() throws {
        var host = pairedHost()
        let other = P256.Signing.PrivateKey()
        let check10 = host.update(hostPush: try hostAddress(gen: 1, sender: other.publicKey), device: device.publicKey, now: t0) == .ignored
        #expect(check10)
        let check11 = host.update(hostPush: try hostAddress(gen: 1, app: "ios"), device: device.publicKey, now: t0) == .ignored
        #expect(check11)
        let stranger = try Address.issue(
            owner: other, binding: binding(owner: other.publicKey, app: "mac", issued: t0), sender: device.publicKey,
            purpose: .peer, gen: 9, expires: t0 + 10)
        let check12 = host.update(hostPush: stranger, device: device.publicKey, now: t0) == .ignored
        #expect(check12)
        let check13 = host.update(hostPush: try hostAddress(gen: 1), device: device.publicKey, now: t0 + 31 * 86_400) == .ignored
        #expect(check13)
        #expect(host.hostPush == nil)
    }

    @Test func aDroppedAddressStaysDroppedUntilANewerOne() throws {
        var host = pairedHost()
        let a = try hostAddress(gen: 3)
        _ = host.update(hostPush: a, device: device.publicKey, now: t0)
        let check14 = host.hostPushGone(sig: a.sig)
        #expect(check14)
        #expect(host.usableHostPush(device: device.publicKey, now: t0) == nil)
        let check15 = host.update(hostPush: a, device: device.publicKey, now: t0) == .same(gen: 3)
        #expect(check15)
        #expect(host.usableHostPush(device: device.publicKey, now: t0) == nil, "the same address doesn't revive")
        // Stored and read back, it stays dropped.
        let back = try JSONDecoder().decode(PairedHost.self, from: JSONEncoder().encode(host))
        #expect(back.hostPushGone && back.hostPush == a)
        _ = host.update(hostPush: try hostAddress(gen: 4), device: device.publicKey, now: t0)
        #expect(host.usableHostPush(device: device.publicKey, now: t0)?.body.gen == 4)
    }
}

@Suite struct SealedPushTests {
    let deviceKeys = SoftwareDeviceKeys()
    let hostSign = P256.Signing.PrivateKey()
    let hostBox = P256.KeyAgreement.PrivateKey()
    let t0: UInt64 = 1_765_700_000

    func pairedHost(app: String = "mac") throws -> PairedHost {
        var host = PairedHost(key: hostSign.publicKey, name: "mac", boxKey: hostBox.publicKey,
                              discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1_765_600_000_000)
        let b = binding(owner: hostSign.publicKey, app: "mac", topic: "com.example.denrei.mac", issued: t0)
        let a = try Address.issue(owner: hostSign, binding: b, sender: deviceKeys.signing.publicKey, purpose: .peer,
                                  gen: 2, expires: t0 + 30 * 86_400)
        _ = host.update(hostPush: a, device: deviceKeys.signing.publicKey, now: t0)
        return host
    }

    @Test func aSealedPushOpensAtTheHost() throws {
        let host = try pairedHost()
        let message = SignalMessage.pushAddresses(["ios": Signed(body: "e30", sig: "AA")], now: t0)
        let body = try SealedPush.toHost(message, host: host, keys: deviceKeys.deviceKeys, urgent: false, now: t0)
        #expect(body.address == host.hostPush)
        let r = try body.request.open(RequestBody.self, key: deviceKeys.signing.publicKey, context: PushContext.request)
        #expect(r.kind == "sealed" && r.urgent == false && r.from == deviceKeys.deviceKeys.id.text)
        #expect(r.expires == t0 + PushLifetime.request)
        guard case .string(let text)? = r.payload else { Issue.record("payload"); return }
        let opened = try Sealed.open(
            .command, hostID: host.id, deviceID: deviceKeys.deviceKeys.id, sender: deviceKeys.signing.publicKey,
            recipient: hostBox, sealed: Base64URL.decode(text))
        // The message as given, with the enrollment it is sealed for.
        #expect(opened == SealedPush.withEnrollment(message, 1_765_600_000_000))
        let fields = try JSONSerialization.jsonObject(with: opened) as? [String: Any]
        #expect(fields?["t"] as? String == "push.addresses" && (fields?["expires"] as? Int).map(UInt64.init) == t0 + 480)
        #expect(fields?["enrollment"] as? Int64 == 1_765_600_000_000)
    }

    @Test func noEnrollmentNoSealedMessage() throws {
        let stored = try pairedHost()
        // A host stored before enrollments were kept: nothing sealed until a welcome names it.
        var data = try JSONEncoder().encode(stored)
        var object = try #require(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        object["enrollment"] = nil
        data = try JSONSerialization.data(withJSONObject: object)
        var host = try JSONDecoder().decode(PairedHost.self, from: data)
        #expect(host.enrollment == nil)
        #expect(throws: SealedPush.Failure.noEnrollment) {
            try SealedPush.toHost(Data("{}".utf8), host: host, keys: deviceKeys.deviceKeys, urgent: true, now: t0)
        }
        let changed = host.update(enrollment: 1_765_600_000_001)
        #expect(changed)
        let same = host.update(enrollment: 1_765_600_000_001)
        let absent = host.update(enrollment: nil)
        #expect(!same && !absent)
        let again = try JSONDecoder().decode(PairedHost.self, from: JSONEncoder().encode(host))
        #expect(again.enrollment == 1_765_600_000_001)
        _ = try SealedPush.toHost(Data("{}".utf8), host: host, keys: deviceKeys.deviceKeys, urgent: true, now: t0)
    }

    @Test func theEnrollmentGoesFirstAndTheRestStaysAsItWas() {
        #expect(SealedPush.withEnrollment(Data("{}".utf8), 7) == Data(#"{"enrollment":7}"#.utf8))
        #expect(SealedPush.withEnrollment(Data(" { } ".utf8), 7) == Data(#" {"enrollment":7 } "#.utf8))
        #expect(SealedPush.withEnrollment(Data(#"{"n":1.50}"#.utf8), 7) == Data(#"{"enrollment":7,"n":1.50}"#.utf8))
        #expect(SealedPush.withEnrollment(Data("[1]".utf8), 7) == nil)
        #expect(SealedPush.withEnrollment(Data("".utf8), 7) == nil)
        #expect(SealedPush.withEnrollment(Data(#"{"t":"cmd"}"#.utf8), 7, revision: 1) == Data(#"{"enrollment":7,"rev":1,"t":"cmd"}"#.utf8))
    }

    /// A sealed command says the revision it is written in; a signaling message doesn't.
    @Test func aSealedCommandSaysItsRevision() throws {
        let host = try pairedHost()
        func sealed(_ message: String) throws -> [String: Any] {
            let body = try SealedPush.toHost(Data(message.utf8), host: host, keys: deviceKeys.deviceKeys, urgent: true, now: t0)
            let r = try body.request.open(RequestBody.self, key: deviceKeys.signing.publicKey, context: PushContext.request)
            guard case .string(let text)? = r.payload else { throw DenreiError.malformed("payload") }
            let opened = try Sealed.open(
                .command, hostID: host.id, deviceID: deviceKeys.deviceKeys.id, sender: deviceKeys.signing.publicKey,
                recipient: hostBox, sealed: Base64URL.decode(text))
            return try #require(try JSONSerialization.jsonObject(with: opened) as? [String: Any])
        }
        let command = try sealed(#"{"t":"cmd","command_id":"c","sent_at":1,"op":"turn.stop","s":"claude:x","gen":1}"#)
        #expect(command["rev"] as? Int == 1 && command["op"] as? String == "turn.stop")
        #expect(try sealed(#"{"t":"liveactivity.other"}"#)["rev"] == nil)
        #expect(throws: SealedPush.Failure.notAnObject) {
            try SealedPush.toHost(Data(#"{"t":"cmd","rev":2}"#.utf8), host: host, keys: deviceKeys.deviceKeys, urgent: true, now: t0)
        }
    }

    @Test func noAddressNoPush() throws {
        var host = try pairedHost()
        _ = host.hostPushGone(sig: host.hostPush!.sig)
        #expect(throws: SealedPush.Failure.noAddress) {
            try SealedPush.toHost(Data("{}".utf8), host: host, keys: deviceKeys.deviceKeys, urgent: true, now: t0)
        }
    }

    @Test func launchCommandsAreNeverSealed() throws {
        let host = try pairedHost()
        for op in Command.channelOnlyOps {
            #expect(throws: SealedPush.Failure.channelOnly) {
                try SealedPush.toHost(
                    Data(#"{"t":"cmd","op":"\#(op)","command_id":"c","sent_at":1}"#.utf8), host: host,
                    keys: deviceKeys.deviceKeys, urgent: true, now: t0)
            }
        }
        _ = try SealedPush.toHost(
            Data(#"{"t":"cmd","op":"turn.stop","s":"claude:a","command_id":"c","sent_at":1}"#.utf8), host: host,
            keys: deviceKeys.deviceKeys, urgent: true, now: t0)
    }

    @Test func aMessageTooLargeForAPushWaitsForAChannel() throws {
        let host = try pairedHost()
        let big = Data(#"{"t":"cmd","text":""#.utf8) + Data(repeating: 0x61, count: 3000) + Data(#""}"#.utf8)
        #expect(throws: SealedPush.Failure.tooLarge) {
            try SealedPush.toHost(big, host: host, keys: deviceKeys.deviceKeys, urgent: true, now: t0)
        }
        // The budget is the APNs payload's, as the gateway builds it.
        let payload = PushBudget.sealedPayload(app: "mac", urgent: true, from: "f", sealed: "s").serialized
        #expect(payload == #"{"aps":{"alert":{"title":"denrei","body":"A device is connecting"},"content-available":1},"denrei":{"v":1,"f":"f","s":"s"}}"#)
        let ios = PushBudget.sealedPayload(app: "ios", urgent: true, from: "f", sealed: "s").serialized
        #expect(ios == #"{"aps":{"alert":{"title":"denrei","loc-key":"Your Mac answered"},"content-available":1,"mutable-content":1},"denrei":{"v":1,"f":"f","s":"s"}}"#)
    }

    @Test func signalsFromTheHostAreReadOnce() throws {
        var replay = ReplayGuard()
        let push = try #require(try pairedHost().hostPush)
        let id = Base64URL.encode(Data(repeating: 7, count: 16))
        let json = Data(JSONText.object([
            ("t", .string("host.address")), ("id", .string(id)), ("expires", .uint(t0 + 480)),
            ("push", push.json), ("discovery_key", .string(Base64URL.encode(Data(repeating: 2, count: 32)))),
            ("discovery_epoch", .uint(2)),
        ]).serialized.utf8)
        let check16 = Signal.parse(json, now: t0, replay: &replay)
            == .hostAddress(push: push, discoveryKey: DiscoveryKey(key: Data(repeating: 2, count: 32), epoch: 2))
        #expect(check16)
        let check17 = Signal.parse(json, now: t0 + 1, replay: &replay) == nil
        #expect(check17, "replayed")
        var fresh = ReplayGuard()
        let check18 = Signal.parse(json, now: t0 + 480, replay: &fresh) == nil
        #expect(check18, "expired")
        let check19 = Signal.parse(json, now: t0 - 200, replay: &fresh) == nil
        #expect(check19, "expires too late")
        let ack = Data(#"{"t":"address.ack","id":"\#(Base64URL.encode(Data(repeating: 8, count: 16)))","expires":\#(t0 + 60),"slot":"ios","gen":4}"#.utf8)
        let check20 = Signal.parse(ack, now: t0, replay: &replay) == .addressAck(slot: "ios", gen: 4)
        #expect(check20)
    }

    @Test func unpairingSignalsNameTheirEnrollmentAndAreReadOnce() throws {
        var replay = ReplayGuard()
        let id = Base64URL.encode(Data(repeating: 3, count: 16))
        let unpaired = Data(#"{"t":"unpaired","id":"\#(id)","expires":\#(t0 + 300),"enrollment":1765600000000}"#.utf8)
        #expect(Signal.parse(unpaired, now: t0, replay: &replay) == .unpaired(enrollment: 1_765_600_000_000))
        #expect(Signal.parse(unpaired, now: t0 + 1, replay: &replay) == nil, "replayed")
        let ack = Data(#"{"t":"unpaired.ack","id":"\#(PushBody.randomID())","expires":\#(t0 + 300),"enrollment":5}"#.utf8)
        #expect(Signal.parse(ack, now: t0, replay: &replay) == .unpairedAck(enrollment: 5))
        // Without the enrollment it names, either is dropped.
        for t in ["unpaired", "unpaired.ack"] {
            let bare = Data(#"{"t":"\#(t)","id":"\#(PushBody.randomID())","expires":\#(t0 + 300)}"#.utf8)
            #expect(Signal.parse(bare, now: t0, replay: &replay) == nil)
            let text = Data(#"{"t":"\#(t)","id":"\#(PushBody.randomID())","expires":\#(t0 + 300),"enrollment":"5"}"#.utf8)
            #expect(Signal.parse(text, now: t0, replay: &replay) == nil)
        }
    }

    @Test func theDevicesUnpairingMessagesCarryTheEnrollmentTheyAreSealedFor() throws {
        let host = try pairedHost()
        let reply = Signed(body: "e30", sig: "AA")
        for (message, t) in [(SignalMessage.unpaired(reply: reply, now: t0), "unpaired"), (SignalMessage.unpairedAck(now: t0), "unpaired.ack")] {
            let body = try SealedPush.toHost(message, host: host, keys: deviceKeys.deviceKeys, urgent: false, now: t0)
            let r = try body.request.open(RequestBody.self, key: deviceKeys.signing.publicKey, context: PushContext.request)
            guard case .string(let text)? = r.payload else { Issue.record("payload"); return }
            let opened = try Sealed.open(
                .command, hostID: host.id, deviceID: deviceKeys.deviceKeys.id, sender: deviceKeys.signing.publicKey,
                recipient: hostBox, sealed: Base64URL.decode(text))
            let fields = try #require(try JSONSerialization.jsonObject(with: opened) as? [String: Any])
            #expect(fields["t"] as? String == t && fields["enrollment"] as? Int64 == 1_765_600_000_000)
            #expect(try Base64URL.decode(fields["id"] as! String).count == 16)
            #expect((fields["expires"] as? Int).map(UInt64.init) == t0 + 480)
            #expect((fields["reply"] as? [String: String]) == (t == "unpaired" ? ["body": "e30", "sig": "AA"] : nil))
        }
        #expect(!String(decoding: SignalMessage.unpaired(reply: nil, now: t0), as: UTF8.self).contains("reply"))
    }

    @Test func aHostAddressNeedsItsDiscoveryKeyAndEpoch() throws {
        let push = try #require(try pairedHost().hostPush)
        let good = JSONText.string(Base64URL.encode(Data(repeating: 2, count: 32)))
        let cases: [(JSONText?, JSONText?)] = [
            (nil, .uint(1)), (.string("short"), .uint(1)), (.uint(5), .uint(1)),
            (good, nil), (good, .uint(0)), (good, .string("1")), (good, .value(.number(1.5))), (good, .int(-1)),
        ]
        for (key, epoch) in cases {
            var replay = ReplayGuard()
            var fields: [(String, JSONText)] = [
                ("t", .string("host.address")), ("id", .string(PushBody.randomID())), ("expires", .uint(t0 + 480)),
                ("push", push.json),
            ]
            if let key { fields.append(("discovery_key", key)) }
            if let epoch { fields.append(("discovery_epoch", epoch)) }
            let json = Data(JSONText.object(fields).serialized.utf8)
            let refused = Signal.parse(json, now: t0, replay: &replay) == nil
            #expect(refused, "\(String(describing: key)) \(String(describing: epoch))")
        }
        // Nor without the address.
        var replay = ReplayGuard()
        let json = Data(JSONText.object([
            ("t", .string("host.address")), ("id", .string(PushBody.randomID())), ("expires", .uint(t0 + 480)),
            ("discovery_key", good), ("discovery_epoch", .uint(1)),
        ]).serialized.utf8)
        let refused = Signal.parse(json, now: t0, replay: &replay) == nil
        #expect(refused)
    }

    @Test func readsTheDenreiContentOfAPush() {
        let c = Data(repeating: 9, count: 32)
        let bind: [AnyHashable: Any] = ["aps": ["content-available": 1], "denrei": ["v": 1, "bind": ["c": Base64URL.encode(c), "t": 1_765_700_000]]]
        #expect(PushPayload(bind) == .bindChallenge(c: c, t: 1_765_700_000))
        let sealed: [AnyHashable: Any] = ["denrei": ["v": 1, "f": "abc", "s": "AAEC"]]
        #expect(PushPayload(sealed) == .sealed(from: "abc", sealed: Data([0, 1, 2])))
        #expect(PushPayload(["denrei": ["v": 2, "f": "abc", "s": "AAEC"]]) == nil)
        #expect(PushPayload(["aps": [:]]) == nil)
    }
}

// MARK: - The gateway client

final class FakeGateway: Sendable {
    struct Answer: Sendable {
        var status: Int
        var body: String
        var headers: [String: String] = [:]
    }

    let requests = Mutex<[URLRequest]>([])
    let answer: Mutex<Answer>

    init(_ answer: Answer) { self.answer = Mutex(answer) }

    var send: GatewayClient.Send {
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

@Suite struct ExactNumberTests {
    @Test func signedRequestsTakeOnlyExactIntegers() throws {
        let sender = P256.Signing.PrivateKey()
        let address = Signed(body: "e30", sig: "AAAA")
        func body(_ payload: JSONValue) throws(DenreiError) -> PushBody {
            try PushBody(sender: sender, address: address, request: RequestBody(kind: "sealed", expires: 1, payload: payload))
        }
        let limit = Int64(1 << 53) - 1
        _ = try body(.object(["n": .integer(limit), "m": .integer(-limit), "a": .array([.integer(1), .string("x")])]))
        for bad: JSONValue in [
            .integer(limit + 1), .integer(-limit - 1), .number(1.5), .number(1e20),
            .object(["deep": .array([.integer(Int64.max)])]),
        ] {
            #expect(throws: DenreiError.self) { try body(bad) }
        }
        // A large integer read from JSON stays a large integer, and is refused rather than rounded.
        let read = try JSONDecoder().decode(JSONValue.self, from: Data("9007199254740993".utf8))
        #expect(read == .integer(9_007_199_254_740_993))
        #expect(!read.exactInJSON)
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

@Suite struct GatewayClientTests {
    let owner = P256.Signing.PrivateKey()

    @Test func checksTheURL() throws {
        #expect(try GatewayClient(base: "https://gw.example/").base.absoluteString == "https://gw.example")
        #expect(try GatewayClient(base: "https://gw.example/base/").base.absoluteString == "https://gw.example/base")
        #expect(throws: Never.self) { try GatewayClient(base: "http://127.0.0.1:8787") }
        for bad in ["http://gw.example", "https://u:p@gw.example", "https://gw.example/?x=1", "ftp://gw.example", "gw.example"] {
            #expect(throws: GatewayError.badURL, "\(bad)") { try GatewayClient(base: bad) }
        }
    }

    @Test func bindsAndConfirms() async throws {
        let fake = FakeGateway(.init(status: 202, body: #"{"ok":true}"#))
        let gw = try GatewayClient(base: "https://gw.example", send: fake.send)
        let ownerText = Base64URL.encode(owner.publicKey.sec1)
        try await gw.bind(token: "ab", app: "ios", owner: ownerText)
        #expect(fake.requests.withLock { $0.last?.url?.absoluteString } == "https://gw.example/v1/bind")
        var body = try fake.lastBody()
        #expect(body["token"] as? String == "ab" && body["app"] as? String == "ios" && body["renew"] == nil)

        let current = binding(owner: owner.publicKey, issued: 1)
        try await gw.bind(token: "ab", app: "ios", owner: ownerText, renew: try GatewayClient.renewal(of: current, t: 5, signer: owner))
        body = try fake.lastBody()
        let renew = try #require(body["renew"] as? [String: Any])
        #expect(renew["t"] as? Int == 5)
        try owner.publicKey.verify(Base64URL.decode(renew["sig"] as! String), over: PushBytes.renewMessage(bindingSig: current.sig, t: 5))

        fake.answer.withLock { $0 = .init(status: 200, body: #"{"binding":{"body":"e30","sig":"AA"}}"#) }
        let c = Data(repeating: 3, count: 32)
        let got = try await gw.confirm(token: "ab", app: "ios", owner: owner, t: 9, c: c)
        #expect(got == Signed(body: "e30", sig: "AA"))
        body = try fake.lastBody()
        #expect(body["c"] as? String == Base64URL.encode(c) && body["t"] as? Int == 9 && body["owner"] as? String == ownerText)
        try owner.publicKey.verify(Base64URL.decode(body["sig"] as! String), over: PushBytes.confirmMessage(c))
    }

    @Test func eachRequestHasItsTimeout() async throws {
        let fake = FakeGateway(.init(status: 202, body: #"{"ok":true}"#))
        #expect(try GatewayClient(base: "https://gw.example", send: fake.send).timeout == 15)
        let quick = try GatewayClient(base: "https://gw.example", timeout: 8, send: fake.send)
        try await quick.bind(token: "ab", app: "ios", owner: "o")
        #expect(fake.requests.withLock { $0.last?.timeoutInterval } == 8)
    }

    @Test(arguments: [
        (410, #"{"error":"Unregistered"}"#, [:], GatewayError.unregistered),
        (413, "{}", [:], .tooLarge),
        (429, "{}", ["Retry-After": "17"], .rateLimited(retryAfter: 17)),
        (429, "{}", [:], .rateLimited(retryAfter: 60)),
        (403, #"{"error":"address signature"}"#, [:], .refused(status: 403, message: "address signature")),
        (502, "not json", [:], .refused(status: 502, message: "")),
    ] as [(Int, String, [String: String], GatewayError)])
    func mapsErrors(status: Int, body: String, headers: [String: String], expected: GatewayError) async throws {
        let fake = FakeGateway(.init(status: status, body: body, headers: headers))
        let gw = try GatewayClient(base: "https://gw.example", send: fake.send)
        await #expect(throws: expected) { try await gw.bind(token: "ab", app: "ios", owner: "x") }
    }

    @Test func aMalformedBindingIsAnError() async throws {
        let fake = FakeGateway(.init(status: 200, body: #"{"ok":true}"#))
        let gw = try GatewayClient(base: "https://gw.example", send: fake.send)
        await #expect(throws: GatewayError.malformed) {
            try await gw.confirm(token: "ab", app: "ios", owner: owner, t: 1, c: Data(count: 32))
        }
    }

    @Test func pushesTheBody() async throws {
        let fake = FakeGateway(.init(status: 200, body: #"{"ok":true}"#))
        let gw = try GatewayClient(base: "https://gw.example", send: fake.send)
        let v = PushVectors.shared
        let body = try PushBody(
            sender: Vectors.shared.signingKey("device"), address: v.address,
            request: RequestBody(kind: "sealed", urgent: true, from: "x", expires: 1, payload: .string("AA")))
        try await gw.push(body)
        #expect(fake.requests.withLock { $0.last?.httpBody } == body.jsonData)
        #expect(fake.requests.withLock { $0.last?.url?.path() } == "/v1/push")
    }
}
