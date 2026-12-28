import CryptoKit
import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// A pairing as the device core says it goes (docs/spec/06-security.md#pairing).
@MainActor
struct PairingTests {
    let directory = URL.temporaryDirectory.appending(path: "pairing-\(UUID().uuidString)")

    private func app() -> (AppModel, FakeDevice) {
        var device: FakeDevice?
        let model = AppModel(
            store: HostStore(url: directory.appending(path: "hosts.json"), secrets: MemorySecrets()),
            outbox: Outbox(url: directory.appending(path: "outbox.json")), unpairings: Unpairings(secrets: MemorySecrets()),
            identity: { SoftwareDeviceKeys().deviceKeys },
            open: { _, hosts, _ in
                device = FakeDevice(hosts: hosts)
                return device
            })
        return (model, device!)
    }

    private func say(_ model: AppModel, _ kind: String, _ fields: [String: JSONValue] = [:]) throws {
        let said = fields.merging(["pairing": .integer(1)]) { a, _ in a }
        model.heard(link: 0, host: "", kind: kind, json: try JSONEncoder().encode(said))
    }

    private func paired() -> PairedHost {
        PairedHost(key: P256.Signing.PrivateKey().publicKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                   discoveryKey: nil, enrollment: 1_765_600_000_000)
    }

    @Test func theWordsAreComparedAndThenTheMacComes() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, device) = app()
        let pairing = try model.pair("  denrei://pair \n", name: "iPhone")
        #expect(device.told("pair").first?["link"] == .string("denrei://pair"))
        #expect(device.told("pair").first?["name"] == .string("iPhone"))
        async let compared: Void = pairing.compared()
        let words = ["a", "b", "c", "d", "e", "f"]
        try say(model, "pair.words", ["words": .array(words.map(JSONValue.string)), "name": .string("Desk")])
        try await compared
        #expect(pairing.words == words && pairing.hostName == "Desk")
        pairing.confirm()
        #expect(device.told("answer_pairing").map { $0["matches"] } == [.bool(true)])
        let host = paired()
        async let outcome = pairing.outcome()
        try say(model, "pair.done", ["host": host.inJSON])
        #expect(try await outcome.id == host.id)
        // Closing the sheet now takes nothing back.
        pairing.giveUp()
        #expect(device.told("answer_pairing").count == 1)
    }

    @Test func aFailureEndsBothWaits() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, _) = app()
        let pairing = try model.pair("x", name: "iPhone")
        try say(model, "pair.failed", ["error": .object(["code": .string("code_closed")])])
        await #expect(throws: ConnectionFailed("code_closed")) { try await pairing.compared() }
        await #expect(throws: ConnectionFailed("code_closed")) { _ = try await pairing.outcome() }
    }

    @Test func aMacThatConfirmedAsItWasGivenUpIsUnpaired() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, device) = app()
        let pairing = try model.pair("x", name: "iPhone")
        pairing.giveUp()
        #expect(device.told("answer_pairing").map { $0["matches"] } == [.bool(false)])
        await #expect(throws: ConnectionFailed.closed) { _ = try await pairing.outcome() }
        let host = paired()
        try say(model, "pair.done", ["host": host.inJSON])
        #expect(model.hosts.isEmpty && model.unpairings.record(for: host.id.text) != nil)
        #expect(device.told("unpair").count == 1)
    }

    @Test func onceGivenUpWithItsWordsShownItIsOver() throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, device) = app()
        let pairing = try model.pair("x", name: "iPhone")
        try say(model, "pair.words", ["words": .array([]), "name": .string("Desk")])
        pairing.confirm()
        pairing.giveUp()
        // The Mac had paired by then: the core tells it, and the app keeps it until that is done.
        let host = paired()
        try say(model, "pair.given_up", ["spent": .bool(true), "host": host.inJSON])
        #expect(model.unpairings.record(for: host.id.text) != nil && model.pendingLink == nil)
        #expect(device.told("unpair").count == 1)
    }

    @Test(arguments: [(true, false, true), (true, true, false), (false, false, false)])
    func aLinkStillGoodComesBackUnlessTheUserGaveItUp(interrupted: Bool, spent: Bool, back: Bool) throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, _) = app()
        let pairing = try model.pair("the link", name: "iPhone")
        pairing.giveUp(givingLinkBack: interrupted)
        #expect(model.pendingLink == nil, "not before the core says what became of it")
        try say(model, "pair.given_up", ["spent": .bool(spent)])
        #expect(model.pendingLink == (back ? "the link" : nil))
    }
}
