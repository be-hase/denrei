import CryptoKit
import Foundation
import Testing

@testable import DenreiKit

@Suite struct HubLinkTests {
    func host(
        _ name: String, at address: String?, hub: Bool = false, localOnly: Bool = false, enrollment: Int64? = 1
    ) throws -> PairedHost {
        let key = P256.Signing.PrivateKey()
        var h = PairedHost(
            key: key.publicKey, name: name, boxKey: P256.KeyAgreement.PrivateKey().publicKey, discoveryKey: nil,
            lastAddress: address, enrollment: enrollment)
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
        // No grant, or no enrollment yet, doesn't move the link to another hub: the attempt
        // through it needs them, as for any Mac.
        let unenrolled = try host("unenrolled", at: "192.168.1.3:7300", hub: true, enrollment: nil)
        let next = try host("next", at: "192.168.1.4:7300", hub: true)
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
