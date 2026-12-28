import CryptoKit
import Foundation
import Testing

@testable import DenreiKit

/// Notifications, as the device makes and reads them.
@Suite struct NotifyTests {
    let v = Vectors.shared.notify
    let host = Vectors.shared.signingKey("host")
    let device = Vectors.shared.signingKey("device")
    let push = PushToken(token: Data("token".utf8), app: "app.example", environment: .development)

    // MARK: The address

    @Test func anAddressIsWrittenAsTheMacReadsIt() throws {
        struct Body: Decodable {
            struct Hub: Decodable { let host: String; let enrollment: Int64 }
            let device, host, app, token: String
            let enrollment: Int64
            let hubs: [Hub]
            let expires: UInt64
        }
        let body = try v.address.open(Body.self, key: device.publicKey, context: NotifyAddress.context)
        #expect(body.device == Base64URL.encode(device.publicKey.sec1) && body.host == Base64URL.encode(host.publicKey.sec1))
        let json = NotifyAddress.body(
            device: body.device, host: body.host, enrollment: body.enrollment,
            push: PushToken(token: v.token, app: body.app, environment: .development), sealed: body.token,
            hubs: body.hubs.map { ($0.host, $0.enrollment) }, expires: body.expires)
        #expect(json.serialized == v.address_json)
        #expect(body.expires == v.now + NotifyAddress.lifetime)
    }

    /// Opens a token as the gateway does.
    private func open(token: String, device: String) throws -> Data {
        let sealed = try Base64URL.decode(token)
        var receiver = try HPKE.Recipient(
            privateKey: P256.KeyAgreement.PrivateKey(rawRepresentation: v.gateway_secret), ciphersuite: Sealed.suite,
            info: NotifyAddress.tokenInfo(device: device), encapsulatedKey: sealed.prefix(65))
        return try receiver.open(sealed.dropFirst(65))
    }

    @Test func onlyTheGatewayOpensTheTokenInThisDevicesAddress() throws {
        let key = Base64URL.encode(device.publicKey.sec1)
        #expect(NotifyAddress.tokenInfo(device: key) == v.token_info)
        struct Body: Decodable { let token: String }
        #expect(try open(token: v.address.decode(Body.self).token, device: key) == v.token)

        let gateway = try NotifyAddress.gatewayKey(Base64URL.encode(v.gateway_public))
        let sealed = try NotifyAddress.seal(token: push.token, device: key, gateway: gateway)
        #expect(try open(token: sealed, device: key) == push.token)
        #expect(throws: (any Error).self) { try open(token: sealed, device: Base64URL.encode(host.publicKey.sec1)) }
    }

    @Test func whatTheMacIsToldNamesItsHubs() throws {
        let key = P256.KeyAgreement.PrivateKey().publicKey
        let gateway = try NotifyAddress.gatewayKey(Base64URL.encode(v.gateway_public))
        let hubs = (0..<5).map { n in
            NotifyHub(key: P256.Signing.PrivateKey().publicKey, boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                      enrollment: Int64(n), addresses: ["192.168.1.\(n):1"])
        }
        let set = try NotifyAddress.set(
            [.answer], host: host.publicKey, enrollment: 7, push: push, key: key, gateway: gateway, hubs: hubs,
            signer: device, now: 1000)
        struct Body: Decodable {
            struct Hub: Decodable { let host: String; let enrollment: Int64 }
            let v: Int, enrollment: Int64, service: String, app: String, env: String, hubs: [Hub], expires: UInt64
        }
        let body = try #require(set.address).open(Body.self, key: device.publicKey, context: NotifyAddress.context)
        #expect(body.v == 1 && body.enrollment == 7 && body.service == "apns" && body.app == "app.example" && body.env == "development")
        #expect(body.expires == 1000 + 30 * 86_400)
        #expect(set.hubs.count == 4 && set.hubs.map(\.host) == body.hubs.map(\.host) && body.hubs.map(\.enrollment) == [0, 1, 2, 3])
        #expect(set.hubs[1].addresses == ["192.168.1.1:1"] && set.key == Base64URL.encode(key.x963Representation) && set.on == [.answer])
    }

    // MARK: What it says

    private func keys(on: [NotifyGroup] = [.answer, .done], locked: Bool = false, enrollment: Int64 = 1_765_600_000_000) throws -> NotifyKeys {
        NotifyKeys(
            device: KeyID(publicKey: device.publicKey), key: try .init(rawRepresentation: v.content.notify_secret), locked: locked,
            hosts: [v.host_id: .init(key: host.publicKey.sec1, name: "Mac mini", enrollment: enrollment, on: on)])
    }

    private func arrived(_ message: String? = nil, host: String? = nil) -> NotifyPayload? {
        NotifyPayload(["aps": [String: Any](), "denrei": ["host": host ?? v.host_id, "message": message ?? v.content.message]])
    }

    /// A message of this Mac's.
    private func sealed(_ json: String, by signer: P256.Signing.PrivateKey? = nil) throws -> String {
        Base64URL.encode(try Sealed.seal(
            hostID: KeyID(publicKey: host.publicKey), deviceID: KeyID(publicKey: device.publicKey), signer: signer ?? host,
            recipient: .init(x963Representation: v.content.notify_public), payload: Data(json.utf8)))
    }

    private func content(reason: String = "done", event: String = "e", t: UInt64? = nil, title: String? = "\"Fix it\"") -> String {
        "{\"event\":\"\(event)\",\"t\":\(t ?? v.now),\"enrollment\":1765600000000,\"s\":\"codex:1\",\"reason\":\"\(reason)\",\"title\":\(title ?? "null")}"
    }

    @Test func aMessageOpensToWhatTheMacWrote() throws {
        #expect(Sealed.info(hostID: KeyID(publicKey: host.publicKey), deviceID: KeyID(publicKey: device.publicKey)) == v.content.info)
        let content = try keys().open(try #require(arrived()))
        #expect(content.event == "j5qZdF7ve7kK5TnLPr3AQA" && content.t == v.now && content.reason == .approval)
        #expect(content.session == "claude:6f1e2a3b-0000-4000-8000-000000000000" && content.title == "Fix the “login” tests")
    }

    @Test func aSealedMessageIsCheckedWhole() throws {
        let (hostID, deviceID) = (KeyID(publicKey: host.publicKey), KeyID(publicKey: device.publicKey))
        let key = try P256.KeyAgreement.PrivateKey(rawRepresentation: v.content.notify_secret)
        func open(_ sealed: Data, host: KeyID? = nil, sender: P256.Signing.PublicKey? = nil) throws -> Data {
            try Sealed.open(
                hostID: host ?? hostID, deviceID: deviceID, sender: sender ?? self.host.publicKey, recipient: key, sealed: sealed)
        }
        let sealed = try Base64URL.decode(v.content.message)
        #expect(try open(sealed) == Data(v.content.json.utf8))
        #expect(throws: DenreiError.badSignature) { try open(sealed, sender: device.publicKey) }
        #expect(throws: DenreiError.crypto, "bound to the ids") { try open(sealed, host: deviceID, sender: device.publicKey) }
        var tampered = sealed
        tampered[tampered.count - 1] ^= 1
        #expect(throws: DenreiError.crypto) { try open(tampered) }
        // `enc` is an uncompressed point: a hybrid prefix is refused before anything else.
        var hybrid = sealed
        hybrid[0] = 0x06
        #expect(throws: DenreiError.malformed("enc")) { try open(hybrid) }
        #expect(throws: DenreiError.malformed("sealed")) { try open(sealed.prefix(80)) }
    }

    @Test func onlyThePairedMacsWordOpens() throws {
        let payload = try #require(arrived())
        #expect(throws: DenreiError.self, "another enrollment") { try keys(enrollment: 1).open(payload) }
        #expect(throws: DenreiError.self, "signed by another") {
            try keys().open(try #require(arrived(sealed(content(), by: P256.Signing.PrivateKey()))))
        }
        #expect(throws: DenreiError.self, "a Mac not paired") {
            try keys().open(try #require(arrived(host: KeyID(publicKey: device.publicKey).text)))
        }
        var wrong = try keys()
        wrong.hosts[v.host_id]?.key = device.publicKey.sec1
        #expect(throws: DenreiError.self, "a key that isn't the id's") { try wrong.open(payload) }
        #expect(NotifyPayload(["aps": [String: Any]()]) == nil && NotifyPayload(["denrei": ["host": "x"]]) == nil)
    }

    private func shown(_ json: String, keys: NotifyKeys, now: UInt64? = nil, seen: Bool = false) throws -> NotifyShown {
        NotifyShown.make(arrived(try sealed(json)), keys: keys, now: now ?? v.now) { _ in seen }
    }

    @Test func eachReasonHasItsWords() throws {
        let reasons = [
            "approval": "Waiting for your approval", "question": "Has a question for you", "failed": "Stopped by an error",
            "undelivered": "An instruction wasn't delivered", "done": "Work finished",
        ]
        for (reason, words) in reasons {
            let shown = try shown(content(reason: reason), keys: keys())
            #expect(shown == NotifyShown(words: .init(title: "Fix it", body: words), sound: true))
        }
        #expect(try shown(content(reason: "new"), keys: keys()) == .asItCame)
    }

    @Test func aTitleThatIsMissingOrHiddenGivesWayToTheMacsName() throws {
        #expect(try shown(content(title: nil), keys: keys()).words?.title == "Mac mini")
        #expect(try shown(content(title: "\"\""), keys: keys()).words?.title == "Mac mini")
        #expect(try shown(content(), keys: keys(locked: true)).words == .init(title: "Mac mini", body: "Work finished"))
    }

    @Test func whatDoesntOpenOrIsOldStaysAsItCame() throws {
        #expect(NotifyShown.make(nil, keys: try keys(), now: v.now) { _ in false } == .asItCame)
        #expect(NotifyShown.make(arrived(), keys: nil, now: v.now) { _ in false } == .asItCame)
        #expect(NotifyShown.make(arrived("AAAA"), keys: try keys(), now: v.now) { _ in false } == .asItCame)
        #expect(try shown(content(), keys: keys(), now: v.now + 2 * 86_400) == .asItCame)
        #expect(try shown(content(), keys: keys(), now: v.now + 2 * 86_400 - 1).words != nil)
        #expect(try shown(content(t: .max), keys: keys()).words != nil, "a Mac's clock ahead")
    }

    @Test func oneTurnedOffIsQuietAndSaysNothing() throws {
        #expect(try shown(content(), keys: keys(on: [.answer])) == NotifyShown(words: nil, sound: false))
        #expect(try shown(content(reason: "failed"), keys: keys(on: [.answer])).words != nil)
        #expect(try shown(content(reason: "undelivered"), keys: keys(on: [.done])) == NotifyShown(words: nil, sound: false))
    }

    @Test func anEventToldAgainMakesNoSound() throws {
        let again = try shown(content(), keys: keys(), seen: true)
        #expect(again.words != nil && !again.sound)
        var seen = NotifySeen()
        #expect(!seen.take("a", now: 1000) && seen.take("a", now: 1001) && !seen.take("b", now: 1002))
        let later = seen.take("a", now: 1000 + 2 * 86_400)
        #expect(!later, "two days later")
        for n in 0..<300 { _ = seen.take("n\(n)", now: 200_000) }
        #expect(seen.events.map(\.id) == (44..<300).map { "n\($0)" }, "the latest, also within a second")
    }

    @Test func eventsAreKeptInAFile() throws {
        let url = URL.temporaryDirectory.appending(path: "denrei-seen-\(UUID().uuidString)/seen.json")
        defer { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }
        let file = SharedFile<NotifySeen>(url: url)
        #expect(!NotifySeen.take("a", in: file) && NotifySeen.take("a", in: file) && !NotifySeen.take("b", in: file))
    }

    // MARK: Hosts

    private func paired(_ addresses: [String], enrollment: Int64? = 5, _ change: (inout PairedHost) -> Void = { _ in }) -> PairedHost {
        var host = PairedHost(
            key: P256.Signing.PrivateKey().publicKey, name: "Mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
            discoveryKey: nil, enrollment: enrollment)
        _ = host.update(addresses: addresses)
        change(&host)
        return host
    }

    @Test func hubsThatPassNotificationsOnAreNamed() {
        let target = paired(["192.168.1.5:1"]) { _ = $0.update(localOnly: true) }
        let hub = paired(["192.168.1.6:2", "100.64.0.1:2"]) { _ = $0.update(hub: true); _ = $0.update(notifies: true, hubNotifies: true) }
        let older = paired(["192.168.1.7:3"]) { _ = $0.update(hub: true) }
        let away = paired(["192.168.2.6:2"]) { _ = $0.update(hub: true); _ = $0.update(notifies: true, hubNotifies: true) }
        let unknown = paired(["192.168.1.8:2"], enrollment: nil) { _ = $0.update(hub: true); _ = $0.update(notifies: true, hubNotifies: true) }
        let all = [target, older, away, unknown, hub]
        let found = HubLink.notifying(for: target, among: all)
        #expect(found == [NotifyHub(key: hub.key, boxKey: hub.boxKey, enrollment: 5, addresses: ["192.168.1.6:2", "100.64.0.1:2"])])
        var off = target
        off.hubLinkOff = true
        #expect(HubLink.notifying(for: off, among: all).isEmpty)
        var online = target
        _ = online.update(localOnly: false)
        #expect(HubLink.notifying(for: online, among: all).isEmpty, "it sends its own")
    }

    @Test func aHostKeepsWhatTheUserWants() throws {
        var host = paired([])
        #expect(host.notifies == nil && host.notifyOn == [.answer, .done], "on until turned off")
        #expect(host.update(notifies: false, hubNotifies: false) && !host.update(notifies: false, hubNotifies: false))
        let changed = host.update(notifies: true, hubNotifies: true)
        #expect(changed)
        #expect(try JSONDecoder().decode(PairedHost.self, from: JSONEncoder().encode(host)).notifyOn == [.answer, .done])
        host.notifyOn = []
        #expect(try JSONDecoder().decode(PairedHost.self, from: JSONEncoder().encode(host)).notifyOn.isEmpty, "all turned off")
        host.notifyOn = [.done]
        host.notifyTold = [.answer]
        let stored = try JSONDecoder().decode(PairedHost.self, from: JSONEncoder().encode(host))
        #expect(stored.notifies == true && stored.hubNotifies && stored.notifyOn == [.done] && stored.notifyTold == [.answer])
    }
}
