import CryptoKit
import Foundation
import Synchronization
import Testing

@testable import DenreiKit

@Suite struct HubLinkTests {
    let device = SoftwareDeviceKeys()

    func host(
        _ name: String, at address: String?, hub: Bool = false, localOnly: Bool = false, enrollment: Int64? = 1,
        grantFor sender: P256.Signing.PublicKey? = nil, expires: UInt64 = unixNow() + 86_400
    ) throws -> PairedHost {
        let key = P256.Signing.PrivateKey()
        let g = try grant(host: key, sender: sender ?? device.signing.publicKey, expires: expires)
        var h = PairedHost(
            key: key.publicKey, name: name, boxKey: P256.KeyAgreement.PrivateKey().publicKey, discoveryKey: nil,
            lastAddress: address, grant: g, enrollment: enrollment)
        _ = h.update(hub: hub)
        _ = h.update(localOnly: localOnly)
        return h
    }

    @Test(arguments: [
        ("192.168.1.20:7300", "192.168.1.20:7300"),
        ("[fd00::1]:7300", "[fd00::1]:7300"),
        ("[::ffff:192.168.1.20]:7300", "192.168.1.20:7300"),
        ("[fe80::1%en0]:7300", nil),
        ("fe80::1:7300", nil),
        ("mac.local:7300", nil),
        ("192.168.1:7300", nil),
        ("192.168.1.20:0", nil),
        ("192.168.1.20", nil),
    ] as [(String, String?)])
    func forwardIsAPlainLiteralAndAPort(address: String, forward: String?) {
        #expect(HubLink.forward(address) == forward)
    }

    @Test(arguments: [
        ("192.168.1.20:7300", "192.168.1.3:7301", true),
        ("192.168.1.20:7300", "192.168.2.20:7300", false),
        ("[fd00:1:2:3::1]:7300", "[fd00:1:2:3:ffff::9]:1", true),
        ("[fd00:1:2:3::1]:7300", "[fd00:1:2:4::1]:7300", false),
        ("[::ffff:10.0.0.2]:1", "10.0.0.9:2", true),
        ("10.0.0.2:1", "[fd00::1]:1", false),
    ])
    func prefixesAreA24OrA64(a: String, b: String, same: Bool) {
        #expect(HubLink.samePrefix(a, b) == same)
    }

    @Test func aLocalOnlyMacIsLinkedToAHubOnItsNetwork() throws {
        let target = try host("work", at: "192.168.1.20:7300", localOnly: true)
        let elsewhere = try host("far", at: "10.0.0.2:7300", hub: true)
        let notAHub = try host("plain", at: "192.168.1.5:7300")
        let hub = try host("home", at: "192.168.1.3:7300", hub: true)
        let second = try host("other", at: "192.168.1.4:7300", hub: true)
        let all = [target, elsewhere, notAHub, hub, second]
        // The first that fits, in the order given.
        #expect(HubLink.hub(for: target, among: all)?.id == hub.id)
        #expect(HubLink.hub(for: target, among: [second, hub])?.id == second.id)

        var off = target
        off.hubLinkOff = true
        #expect(HubLink.hub(for: off, among: all) == nil, "the user turned the link off")
        let reachable = try host("work", at: "192.168.1.20:7300")
        #expect(HubLink.hub(for: reachable, among: all) == nil, "only a local-only Mac goes through a hub")
        let unknown = try host("work", at: nil, localOnly: true)
        #expect(HubLink.hub(for: unknown, among: all) == nil, "no address to forward to")
        let zoned = try host("work", at: "[fe80::1%en0]:7300", localOnly: true)
        #expect(HubLink.hub(for: zoned, among: all) == nil)
    }

    @Test func aHubIsChosenByItsFlagAndNetworkAlone() throws {
        let target = try host("work", at: "192.168.1.20:7300", localOnly: true)
        for h in [
            try host("local", at: "192.168.1.3:7300", hub: true, localOnly: true),
            try host("nowhere", at: nil, hub: true),
        ] {
            #expect(HubLink.hub(for: target, among: [h]) == nil, "\(h.name)")
        }
        // A grant that lapsed, or no enrollment yet, doesn't move the link to another hub:
        // the attempt through it needs them, as for any Mac.
        let expired = try host("expired", at: "192.168.1.3:7300", hub: true, expires: unixNow() - 1)
        let unenrolled = try host("unenrolled", at: "192.168.1.3:7300", hub: true, enrollment: nil)
        let next = try host("next", at: "192.168.1.4:7300", hub: true)
        #expect(HubLink.hub(for: target, among: [expired, next])?.id == expired.id)
        #expect(HubLink.hub(for: target, among: [unenrolled, next])?.id == unenrolled.id)
        // Not itself, even if it says it's a hub.
        var both = target
        _ = both.update(hub: true)
        #expect(HubLink.hub(for: both, among: [both]) == nil)
    }

    func with(_ host: PairedHost, addresses: [String]) -> PairedHost {
        var h = host
        _ = h.update(addresses: addresses)
        return h
    }

    /// The Macs' own addresses link them, also when the last address the device reached
    /// either at is link-local (as Bonjour gives it).
    @Test func theMacsOwnAddressesLinkThem() throws {
        let linkLocal = "[fe80::1c2b:3a4d:5e6f:7081%en0]:63335"
        let target = with(
            try host("work", at: linkLocal, localOnly: true),
            addresses: ["10.0.0.5:7300", "192.168.1.20:7300", "[fd00:1:2:3::20]:7300"])
        let hub = with(try host("home", at: linkLocal, hub: true), addresses: ["192.168.1.3:7300"])
        #expect(HubLink.hub(for: target, among: [hub])?.id == hub.id)
        // The first of the target's own that the hub shares a prefix with.
        #expect(HubLink.forward(to: target, via: hub) == "192.168.1.20:7300")

        // IPv6 matches IPv6 only.
        let v6Hub = with(try host("v6", at: linkLocal, hub: true), addresses: ["[fd00:1:2:3::3]:7300"])
        #expect(HubLink.forward(to: target, via: v6Hub) == "[fd00:1:2:3::20]:7300")
        let elsewhere = with(try host("far", at: linkLocal, hub: true), addresses: ["[fd00:9::3]:7300", "172.16.0.3:1"])
        #expect(HubLink.hub(for: target, among: [elsewhere]) == nil)

        // Link-local last addresses alone link nothing.
        let bare = try host("work", at: linkLocal, localOnly: true)
        #expect(HubLink.hub(for: bare, among: [try host("home", at: linkLocal, hub: true)]) == nil)
    }

    @Test func withoutOwnAddressesTheLastAddressCounts() throws {
        let target = try host("work", at: "192.168.1.20:7300", localOnly: true)
        let hub = with(try host("home", at: "[fe80::1%en0]:1", hub: true), addresses: ["192.168.1.3:7300"])
        #expect(HubLink.forward(to: target, via: hub) == "192.168.1.20:7300")
        // Once the target sends its own, they count instead.
        let moved = with(target, addresses: ["10.1.0.20:7300"])
        #expect(HubLink.forward(to: moved, via: hub) == nil)
    }

    @Test func addressesFromAWelcomeAreKept() throws {
        let w = try JSONDecoder().decode(Welcome.self, from: Data(#"""
            {"t":"welcome","host":{"name":"m","version":"1","addrs":["192.168.1.3:7300",7,"[fd00::3]:7300","mac.local:1"]},"clock":1,"sessions":[]}
            """#.utf8))
        #expect(w.host.addrs == ["192.168.1.3:7300", "[fd00::3]:7300", "mac.local:1"])
        let none = try JSONDecoder().decode(Welcome.self, from: Data(#"{"t":"welcome","host":{"name":"m","version":"1"},"clock":1,"sessions":[]}"#.utf8))
        #expect(none.host.addrs.isEmpty)

        var h = try host("home", at: nil, hub: true)
        let changed = h.update(addresses: w.host.addrs)
        #expect(changed)
        #expect(h.addresses == ["192.168.1.3:7300", "[fd00::3]:7300"], "only literals with a port")
        let again1 = h.update(addresses: w.host.addrs)
        #expect(!again1)
        _ = h.update(addresses: (1...10).map { "192.168.1.\($0):7300" })
        #expect(h.addresses.count == 8)

        let back = try JSONDecoder().decode(PairedHost.self, from: try JSONEncoder().encode(h))
        #expect(back.addresses == h.addresses)
        // Paired again: kept unless the answer has its own.
        let again = PairedHost(
            key: h.key, name: h.name, boxKey: h.boxKey, discoveryKey: nil, lastAddress: nil, grant: h.grant, enrollment: 2)
        #expect(h.pairedAgain(as: again).addresses == h.addresses)
    }

    @Test func theLinkSwitchAndTheHubFlagAreKept() throws {
        var h = try host("home", at: "192.168.1.3:7300", hub: true)
        h.hubLinkOff = true
        let back = try JSONDecoder().decode(PairedHost.self, from: try JSONEncoder().encode(h))
        #expect(back.hub && back.hubLinkOff)
        let plain = try host("plain", at: nil)
        let json = String(decoding: try JSONEncoder().encode(plain), as: UTF8.self)
        #expect(!json.contains("hub") && !json.contains("addresses"), "false and none are left out")
        let again = try JSONDecoder().decode(PairedHost.self, from: Data(json.utf8))
        #expect(!again.hub && !again.hubLinkOff)
    }

    @Test func aWelcomeSaysWhetherTheMacIsAHub() throws {
        let hub = try JSONDecoder().decode(Welcome.self, from: Data(#"{"t":"welcome","host":{"name":"m","version":"1","hub":true},"clock":1,"sessions":[]}"#.utf8))
        #expect(hub.host.hub)
        let plain = try JSONDecoder().decode(Welcome.self, from: Data(#"{"t":"welcome","host":{"name":"m","version":"1"},"clock":1,"sessions":[]}"#.utf8))
        #expect(!plain.host.hub)
    }
}

/// The internet path through a hub: the hub's relay and keys carry the offer, the target's
/// key pins the channel.
@Suite(.timeLimit(.minutes(1))) struct HubPathTests {
    let deviceKeys = SoftwareDeviceKeys()
    let hubSign = P256.Signing.PrivateKey()
    let hubBox = P256.KeyAgreement.PrivateKey()
    let macSign = P256.Signing.PrivateKey()
    let ice = try! Ice(json: Data(RtcVectors.shared.iceJSON.utf8))
    let hubEnrollment: Int64 = 1_765_600_000_000
    let macEnrollment: Int64 = 1_765_700_000_000

    func hub() throws -> PairedHost {
        let g = try grant(host: hubSign, sender: deviceKeys.signing.publicKey, expires: unixNow() + 86_400)
        var h = PairedHost(
            key: hubSign.publicKey, name: "home", boxKey: hubBox.publicKey, discoveryKey: nil,
            lastAddress: "192.168.1.3:7300", grant: g, enrollment: hubEnrollment)
        _ = h.update(hub: true)
        return h
    }

    /// The local-only Mac behind the hub: no grant of its own reaches the relay.
    func mac(at address: String? = "192.168.1.20:7300") -> PairedHost {
        var h = PairedHost(
            key: macSign.publicKey, name: "work", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
            discoveryKey: nil, lastAddress: address, enrollment: macEnrollment)
        _ = h.update(localOnly: true)
        return h
    }

    /// The hub's relay: it opens offers with the hub's box key and seals replies with its key.
    func relay() -> FakeRelay { FakeRelay(hostSign: hubSign, hostBox: hubBox, device: deviceKeys, ice: ice) }

    func timing() -> InternetTiming {
        var t = InternetTiming()
        t.noAnswer = .seconds(20)
        t.again = .milliseconds(50)
        t.retry = .milliseconds(100)
        t.maxRetry = .milliseconds(400)
        return t
    }

    func hello() -> Hello { Hello(app: .init(version: "t")) }

    /// The target Mac's side of the channel, as the hub forwards it.
    func serve(_ wire: MemoryTransport, as signer: P256.Signing.PrivateKey) async throws {
        let h = try HostHandshake.respond(hostKey: signer, m1: try await wire.next())
        wire.push(h.m2)
        let channel = try h.finish(m3: try await wire.next(), check: .key(deviceKeys.signing.publicKey))
        _ = try channel.open(try await wire.next())  // hello
        let welcome = #"{"t":"welcome","host":{"name":"work","version":"1","internet":false},"clock":1,"sessions":[]}"#
        wire.push(try channel.seal(Data(welcome.utf8)))
    }

    @Test func theOfferIsTheHubsAndTheChannelTheMacs() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.answer)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let (hub, mac) = (try hub(), mac())
        async let connected = path.connect(to: mac, via: hub, keys: deviceKeys.deviceKeys, hello: hello())

        // FakeRelay opened it with the hub's box key: sealed to the hub.
        let request = try await relay.requests.next()
        #expect(request.grant == hub.grant)
        let offer = request.fields
        #expect(offer["t"] as? String == "rtc.offer")
        #expect(offer["enrollment"] as? Int64 == hubEnrollment)
        #expect(offer["forward"] as? String == "192.168.1.20:7300")

        let fake = try await rtc.begun.next()
        try await fake.waitApplied()
        fake.open.append("host 8.8.8.8:1 -> host 8.8.4.4:2")
        try await serve(fake.wire, as: macSign)
        let c = try await connected
        #expect(c.path == .internet("host 8.8.8.8:1 -> host 8.8.4.4:2"))
        #expect(try JSONDecoder().decode(Welcome.self, from: c.welcome).host.name == "work")
        await c.session.close()
    }

    @Test func theChannelPinsTheMacNotTheHub() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.answer)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let (hub, mac) = (try hub(), mac())
        let keys = deviceKeys.deviceKeys
        let connected = Task { () async throws(ConnectionError) in
            try await path.connect(to: mac, via: hub, keys: keys, hello: hello())
        }
        let fake = try await rtc.begun.next()
        try await fake.waitApplied()
        fake.open.append("pair")
        // The hub answering the handshake itself is not the Mac.
        let serving = Task { try await serve(fake.wire, as: hubSign) }
        await #expect(throws: ConnectionError.self) { try await connected.value }
        serving.cancel()
    }

    @Test func anAnswerSealedByTheMacIsntTheHubs() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        // Only the hub's key reads replies, even the target's own.
        relay.reply(.answerBy(macSign), .answer)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let (hub, mac) = (try hub(), mac())
        async let connected = path.connect(to: mac, via: hub, keys: deviceKeys.deviceKeys, hello: hello())
        let fake = try await rtc.begun.next()
        try await fake.waitApplied()
        fake.open.append("pair")
        try await serve(fake.wire, as: macSign)
        _ = try await connected
        #expect(relay.count == 2, "the answer sealed by the Mac was dropped")
    }

    @Test func aHubThatCantReachTheMacSaysSo() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.reject("unreachable"))
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let (hub, mac) = (try hub(), mac())
        await #expect(throws: ConnectionError.hubUnreachable(hub: "home", mac: "work")) {
            try await path.connect(to: mac, via: hub, keys: deviceKeys.deviceKeys, hello: hello())
        }
        #expect(relay.count == 1)
        #expect(
            ConnectionError.hubUnreachable(hub: "home", mac: "work").userText
                == "home couldn't reach work. Connect to work on its network once, so the app learns its address.")
    }

    @Test(arguments: [FakeRelay.Reply.reject("revoked"), .unpaired(1_765_600_000_000)])
    func theHubRemovingThisDeviceIsntTheMacs(reply: FakeRelay.Reply) async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(reply)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let (hub, mac) = (try hub(), mac())
        await #expect(throws: ConnectionError.network(ConnectionError.Reason.hubRemoved)) {
            try await path.connect(to: mac, via: hub, keys: deviceKeys.deviceKeys, hello: hello())
        }
    }

    @Test func withoutAnAddressToForwardToNoOfferGoes() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let hub = try hub()
        for address in [nil, "[fe80::1%en0]:7300"] as [String?] {
            await #expect(throws: ConnectionError.hubUnreachable(hub: "home", mac: "work")) {
                try await path.connect(to: mac(at: address), via: hub, keys: deviceKeys.deviceKeys, hello: hello())
            }
        }
        #expect(relay.count == 0)
    }

    @Test func anOfferWithoutAHubHasNoForward() throws {
        let plain = try JSONSerialization.jsonObject(
            with: SignalMessage.rtcOffer(attempt: Data(count: 16), ice: ice, expires: 1)) as! [String: Any]
        #expect(plain["forward"] == nil)
        let through = try JSONSerialization.jsonObject(
            with: SignalMessage.rtcOffer(attempt: Data(count: 16), ice: ice, expires: 1, forward: "[fd00::1]:7300"))
            as! [String: Any]
        #expect(through["forward"] as? String == "[fd00::1]:7300")
    }

    /// `unreachable` is a hub's word: on a direct attempt, a code like any other unknown.
    @Test func aDirectAttemptDoesntTakeUnreachable() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.reject("unreachable"), .answer)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        // The hub reached directly, as any Mac.
        async let connected = path.connect(to: try hub(), keys: deviceKeys.deviceKeys, hello: hello())
        let fake = try await rtc.begun.next()
        try await fake.waitApplied()
        fake.open.append("pair")
        try await serve(fake.wire, as: hubSign)
        _ = try await connected
        #expect(relay.count == 2)
    }

    /// The link turned off (or the hub forgotten) after the try began: no offer goes.
    @Test func noOfferGoesOnceTheLinkIsOff() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.none, .none, .none)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let (hub, mac) = (try hub(), mac())
        let on = Mutex(true)
        let linked: HubLink.Check = { on.withLock { $0 } }
        let keys = deviceKeys.deviceKeys
        let connected = Task { () async throws(ConnectionError) in
            try await path.connect(to: mac, via: hub, linked: linked, keys: keys, hello: hello())
        }
        _ = try await relay.requests.next()
        on.withLock { $0 = false }
        await #expect(throws: ConnectionError.hubUnlinked) { try await connected.value }
        let sent = relay.count
        #expect(sent >= 1)
        try await Task.sleep(for: .milliseconds(200))
        #expect(relay.count == sent)

        // Off from the start: none at all.
        let (rtc2, relay2) = (FakeRtc(ice: ice), self.relay())
        let path2 = InternetPath(rtc: rtc2, timing: timing(), send: relay2.send)
        await #expect(throws: ConnectionError.hubUnlinked) {
            try await path2.connect(to: mac, via: hub, linked: { false }, keys: keys, hello: hello())
        }
        #expect(relay2.count == 0)
    }

    /// An answer to an offer that left before the link was turned off isn't applied.
    @Test func anAnswerAfterTheLinkIsOffIsDropped() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.late(.milliseconds(300)))
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let (hub, mac) = (try hub(), mac())
        let on = Mutex(true)
        let keys = deviceKeys.deviceKeys
        let connected = Task { () async throws(ConnectionError) in
            try await path.connect(to: mac, via: hub, linked: { on.withLock { $0 } }, keys: keys, hello: hello())
        }
        _ = try await relay.requests.next()
        on.withLock { $0 = false }
        await #expect(throws: ConnectionError.hubUnlinked) { try await connected.value }
        let fake = try await rtc.begun.next()
        #expect(fake.applied.withLock { $0 } == nil)
        #expect(relay.count == 1)
    }

    @Test func aBusyHubIsNamed() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.reject("busy"))
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        let (hub, mac) = (try hub(), mac())
        await #expect(throws: ConnectionError.hubBusy(hub: "home")) {
            try await path.connect(to: mac, via: hub, keys: deviceKeys.deviceKeys, hello: hello())
        }
        #expect(ConnectionError.hubBusy(hub: "home").userText == "home is busy with other connections.")
    }

    /// Through a hub, the hub's failure is the one shown, not the local path's.
    @Test func theHubsFailureIsShown() {
        let local = ConnectionError.network("no route")
        #expect(PathChoice.best(local: local, internet: .noAnswer) == local)
        #expect(PathChoice.best(local: local, internet: .noAnswer, throughHub: true) == .noAnswer)
        #expect(PathChoice.best(local: local, internet: .closed, throughHub: true) == local)
        #expect(PathChoice.best(local: local, internet: nil, throughHub: true) == local)
        // A link that no longer stands is no answer of the hub's: the local path's shows.
        #expect(PathChoice.best(local: local, internet: .hubUnlinked, throughHub: true) == local)
        #expect(PathChoice.best(local: .notFound, internet: .hubUnlinked, throughHub: true) == .notFound)
    }

    /// `reconnect` takes the internet path through the hub when the Mac has none of its own.
    @Test func reconnectGoesThroughTheHub() async throws {
        let (rtc, relay) = (FakeRtc(ice: ice), relay())
        relay.reply(.answer)
        let path = InternetPath(rtc: rtc, timing: timing(), send: relay.send)
        var hub = try hub()
        _ = hub.update(addresses: ["192.0.2.3:7300"])
        let mac = mac(at: "192.0.2.20:7300")
        async let reconnection = ChannelSession.reconnect(
            to: mac, via: hub, keys: deviceKeys.deviceKeys, hello: hello(), internet: path, kept: nil,
            browsing: .milliseconds(200), internetAfter: .zero)
        let request = try await relay.requests.next()
        #expect(request.fields["forward"] as? String == "192.0.2.20:7300")
        let fake = try await rtc.begun.next()
        try await fake.waitApplied()
        fake.open.append("pair")
        try await serve(fake.wire, as: macSign)
        guard case .connected(let c) = try await reconnection else {
            Issue.record("resumed")
            return
        }
        #expect(c.path == .internet("pair"))
        await c.session.close()
    }
}
