import CryptoKit
@testable import DenreiKit
import Foundation
import Testing
import UserNotifications
@testable import Denrei

/// Notifications: what the user turns on reaches the Macs and the extension, and what a tap opens.
@MainActor
struct NotificationsTests {
    final class Phone: NotifySystem {
        var allowed: Notifications.Permission = .allowed
        /// The user's answer to the system's question.
        var answer = true
        var asked = 0
        var registrations = 0
        var list: [(id: String, payload: NotifyPayload)] = []

        func permission() async -> Notifications.Permission { allowed }
        func ask() async -> Bool {
            asked += 1
            allowed = answer ? .allowed : .denied
            return answer
        }
        func register() { registrations += 1 }
        func delivered() async -> [(id: String, payload: NotifyPayload)] { list }
        func remove(_ ids: [String]) { list.removeAll { ids.contains($0.id) } }
    }

    /// What the extension would read.
    final class Shelf {
        var keys: NotifyKeys?
        var unreadable = false
    }

    /// The app with a Mac that takes notification addresses, and what is sent to it.
    @MainActor
    final class App {
        let phone = Phone(), shelf = Shelf()
        let gateway = P256.KeyAgreement.PrivateKey()
        let device = SoftwareDeviceKeys()
        let model: AppModel
        let macKey = P256.Signing.PrivateKey()
        let settings = Settings(defaults: UserDefaults(suiteName: "denrei-notify-\(UUID().uuidString)")!)
        let directory = URL.temporaryDirectory.appending(path: "denrei-notify-\(UUID().uuidString)")
        private(set) var sent: [[String: JSONValue]] = []
        /// How the Mac answers `notify.set`; `nil`: not yet.
        var ok: Bool? = true

        init(build: Bool = true, patience: Duration = .seconds(60)) throws {
            let store = HostStore(url: directory.appending(path: "hosts.json"), secrets: NoSecrets())
            let (phone, shelf, device) = (phone, shelf, device)
            let notifications = Notifications(
                build: build ? NotifyBuild(gateway: gateway.publicKey, app: "app.example", environment: .development) : nil,
                system: phone,
                load: {
                    if shelf.unreadable { throw CocoaError(.fileReadNoPermission) }
                    return shelf.keys
                },
                store: { shelf.keys = $0 }, patience: patience, settings: settings)
            model = AppModel(
                store: store, outbox: Outbox(url: directory.appending(path: "outbox.json")),
                unpairings: Unpairings(secrets: NoSecrets()), notifications: notifications,
                identity: { device.deviceKeys }, open: FakeDevice.open)
        }

        deinit { try? FileManager.default.removeItem(at: directory) }

        /// `on`: what the user has left on.
        func add(
            _ key: P256.Signing.PrivateKey, _ name: String, enrollment: Int64 = 5, on: Set<NotifyGroup> = []
        ) throws -> HostConnection {
            var paired = PairedHost(
                key: key.publicKey, name: name, boxKey: P256.KeyAgreement.PrivateKey().publicKey, discoveryKey: nil, enrollment: enrollment)
            paired.notifyOn = on
            // One paired again keeps what the user chose, as the device core stores it.
            if let before = model.host(paired.id.text) { paired.notifyOn = before.host.notifyOn }
            try model.add(paired)
            let host = try #require(model.host(KeyID(publicKey: key.publicKey).text))
            // What the Mac says comes from `demo`.
            host.device = nil
            host.demoChannel = { [weak self, weak host] data in
                guard let self, let host, let command = try? JSONDecoder().decode([String: JSONValue].self, from: data) else { return }
                guard command["op"] == .string("notify.set") else { return }
                sent.append(command)
                guard let ok, case .string(let id)? = command["id"] else { return }
                host.demo([Data(#"{"t":"result","id":"\#(id)","ok":\#(ok)}"#.utf8)])
            }
            return host
        }

        func online(_ host: HostConnection, _ more: String = #""notify":true"#) {
            host.demo([
                Data(#"{"t":"welcome","host":{"name":"\#(host.hostName)","enrollment":\#(host.host.enrollment ?? 0),\#(more)},"clock":1,"gaps":{},"sessions":[]}"#.utf8),
                Data(#"{"t":"caught_up"}"#.utf8),
            ])
            // The device core stored what the Mac says of itself.
            model.notifications.changed()
        }

        /// Runs what waits.
        func settle() async { for _ in 0..<30 { try? await Task.sleep(for: .milliseconds(5)) } }

        func looked() async {
            model.notifications.becameActive()
            await settle()
        }

        var last: [String: JSONValue] { sent.last ?? [:] }

        /// The address in what was sent last, opened as the Mac does.
        func address() throws -> [String: JSONValue] {
            guard case .object(let o)? = last["address"], case .string(let body)? = o["body"], case .string(let sig)? = o["sig"]
            else { return [:] }
            return try Signed(body: body, sig: sig).open(
                [String: JSONValue].self, key: device.signing.publicKey, context: NotifyAddress.context)
        }
    }

    nonisolated struct NoSecrets: SecretStore {
        func read(_ account: String) throws -> Data? { nil }
        func write(_ account: String, _ data: Data) throws {}
        func delete(_ account: String) -> Bool { true }
    }

    @Test func aTokenThatDoesNotComeIsSaidUntilItDoes() async throws {
        let app = try App(patience: .zero)
        let mac = try app.add(app.macKey, "Mac mini")
        app.online(mac)
        await app.looked()
        #expect(!app.model.notifications.tokenFailed, "nothing on, so none was asked for")
        await app.model.notifications.set(.answer, on: true)
        await app.settle()
        #expect(app.model.notifications.tokenFailed)
        app.model.notifications.registered(Data("token".utf8))
        await app.settle()
        #expect(!app.model.notifications.tokenFailed && mac.host.notifyTold == [.answer])
    }

    @Test func withoutAMacTheQuestionWaits() async throws {
        let app = try App()
        app.phone.allowed = .notAsked
        await app.looked()
        await app.model.notifications.set(.done, on: false)
        await app.model.notifications.set(.done, on: true)
        #expect(app.phone.asked == 0 && app.model.notifications.on == Set(NotifyGroup.allCases))
        app.online(try app.add(app.macKey, "Mac mini"))
        #expect(app.model.notifications.toAsk)
    }

    @Test func oneChoiceIsForEveryMac() async throws {
        let app = try App()
        let all = Set(NotifyGroup.allCases)
        #expect(app.model.notifications.on == all, "no Mac yet")
        // As they were chosen for each: on for any is on.
        let first = try app.add(app.macKey, "Mac mini", on: [.answer])
        #expect(app.model.notifications.on == [.answer] && first.host.notifyOn == [.answer])
        let second = try app.add(P256.Signing.PrivateKey(), "Studio", on: all)
        #expect(second.host.notifyOn == [.answer], "one paired later has what was chosen")
        app.online(first)
        app.online(second)
        app.phone.allowed = .allowed
        await app.looked()
        await app.model.notifications.set(.done, on: true)
        #expect(first.host.notifyOn == all && second.host.notifyOn == all)
        await app.model.notifications.set(.answer, on: false)
        #expect(first.host.notifyOn == [.done] && second.host.notifyOn == [.done] && app.settings.notifyOn == [.done])
    }

    @Test func aFirstMacBringsTheQuestionAndThenNotifies() async throws {
        let app = try App()
        app.phone.allowed = .notAsked
        await app.looked()
        #expect(!app.model.notifications.toAsk, "no Mac yet")
        let mac = try app.add(app.macKey, "Mac mini", on: Set(NotifyGroup.allCases))
        #expect(!app.model.notifications.toAsk, "not known to notify")
        app.online(mac)
        await app.settle()
        #expect(app.model.notifications.toAsk && app.phone.asked == 0)
        await app.model.notifications.askIfNew()
        #expect(!app.model.notifications.toAsk && app.phone.asked == 1 && app.phone.registrations == 1)
        app.model.notifications.registered(Data([1]))
        await app.settle()
        #expect(app.last["on"] == .array([.string("answer"), .string("done")]))
        await app.model.notifications.askIfNew()
        #expect(app.phone.asked == 1)
    }

    @Test func aNoToTheQuestionKeepsTheChoiceAndTellsTheMacNothing() async throws {
        let app = try App()
        app.phone.allowed = .notAsked
        app.phone.answer = false
        await app.looked()
        let mac = try app.add(app.macKey, "Mac mini", on: Set(NotifyGroup.allCases))
        app.online(mac)
        await app.settle()
        await app.model.notifications.askIfNew()
        await app.settle()
        #expect(app.phone.registrations == 0 && app.last["on"] == .array([]) && mac.host.notifyOn.count == 2)
        #expect(!app.model.notifications.toAsk)
    }

    @Test func aFirstMacOfADeviceThatAllowsNotificationsGetsTheToken() async throws {
        let app = try App()
        await app.looked()
        #expect(app.phone.registrations == 0)
        app.online(try app.add(app.macKey, "Mac mini", on: [.done]))
        #expect(app.phone.registrations == 1)
    }

    @Test func withAllTurnedOffTheUserIsntAsked() async throws {
        let app = try App()
        app.phone.allowed = .notAsked
        await app.looked()
        app.online(try app.add(app.macKey, "Mac mini"))
        await app.settle()
        #expect(!app.model.notifications.toAsk)
    }

    @Test func aGroupTurnedOnReachesTheMacAndTheExtension() async throws {
        let app = try App()
        app.phone.allowed = .notAsked
        let mac = try app.add(app.macKey, "Mac mini")
        await app.looked()
        app.online(mac)
        await app.settle()
        #expect(app.sent.count == 1 && app.last["on"] == .array([]) && app.last["address"] == nil, "nothing wanted, and said")
        #expect(app.shelf.keys == nil && app.phone.registrations == 0)

        await app.model.notifications.set(.answer, on: true)
        #expect(app.phone.asked == 1 && app.phone.registrations == 1 && mac.host.notifyOn == [.answer])
        #expect(app.model.notifications.waits(for: mac), "no token yet")
        app.model.notifications.registered(Data("token".utf8))
        await app.settle()
        #expect(app.sent.count == 2 && app.last["on"] == .array([.string("answer")]) && app.last["hubs"] == nil)
        let address = try app.address()
        #expect(address["host"] == .string(Base64URL.encode(app.macKey.publicKey.sec1)) && address["enrollment"] == .integer(5))
        #expect(!app.model.notifications.waits(for: mac) && mac.host.notifyTold == [.answer])
        let keys = try #require(app.shelf.keys)
        #expect(keys.hosts[mac.id] == .init(key: app.macKey.publicKey.sec1, name: "Mac mini", enrollment: 5, on: [.answer]))
        #expect(app.last["key"] == .string(Base64URL.encode(
            try P256.KeyAgreement.PrivateKey(rawRepresentation: keys.key).publicKey.x963Representation)))

        // Told once, until something changes; and at the next channel, with a new address.
        app.model.notifications.changed()
        await app.settle()
        #expect(app.sent.count == 2)
        app.online(mac)
        await app.settle()
        #expect(app.sent.count == 3)
        await app.model.notifications.set(.done, on: true)
        await app.settle()
        #expect(app.sent.count == 4 && app.last["on"] == .array([.string("answer"), .string("done")]) && app.phone.asked == 1)
        #expect(app.shelf.keys?.key == keys.key, "the same key")
    }

    @Test func withoutTheUsersPermissionNothingIsTurnedOn() async throws {
        let app = try App()
        app.phone.allowed = .notAsked
        app.phone.answer = false
        let mac = try app.add(app.macKey, "Mac")
        app.online(mac)
        await app.model.notifications.set(.done, on: true)
        #expect(mac.host.notifyOn.isEmpty && app.shelf.keys == nil && app.model.notifications.permission == .denied)
        await app.model.notifications.set(.done, on: true)
        #expect(app.phone.asked == 1)
    }

    @Test func thePermissionTakenBackTurnsTheMacOff() async throws {
        let app = try App()
        let mac = try app.add(app.macKey, "Mac")
        await app.looked()
        app.model.notifications.registered(Data([1]))
        await app.model.notifications.set(.done, on: true)
        #expect(app.model.notifications.waits(for: mac), "not connected")
        app.online(mac)
        await app.settle()
        #expect(app.last["on"] == .array([.string("done")]))
        app.phone.allowed = .denied
        await app.looked()
        #expect(app.sent.count == 2 && app.last["on"] == .array([]) && app.last["address"] == nil && app.last["key"] == nil)
        #expect(mac.host.notifyOn == [.done] && mac.host.notifyTold.isEmpty, "what the user wants stays")
        app.phone.allowed = .allowed
        await app.looked()
        #expect(app.last["on"] == .array([.string("done")]))
    }

    @Test func aMacThatDoesntTakeAddressesIsntTold() async throws {
        let app = try App()
        let mac = try app.add(app.macKey, "Mac")
        await app.looked()
        app.online(mac, #""internet":true"#)
        await app.settle()
        #expect(app.sent.isEmpty && mac.host.notifies == false && !app.model.notifications.waits(for: mac))
        let without = try App(build: false)
        let other = try without.add(without.macKey, "Mac")
        await without.looked()
        without.online(other)
        await without.settle()
        #expect(without.sent.isEmpty && !without.model.notifications.available, "a build without a gateway key")
    }

    @Test func whatChangesWhileTheMacIsToldIsToldAfter() async throws {
        let app = try App()
        let mac = try app.add(app.macKey, "Mac")
        await app.looked()
        app.model.notifications.registered(Data([1]))
        app.online(mac)
        await app.settle()
        app.ok = nil
        await app.model.notifications.set(.done, on: true)
        await app.settle()
        #expect(app.sent.count == 2 && mac.host.notifyTold.isEmpty, "on its way")
        await app.model.notifications.set(.done, on: false)
        await app.settle()
        #expect(app.sent.count == 2, "one at a time")
        guard case .string(let id)? = app.last["id"] else { Issue.record("no id"); return }
        app.ok = true
        mac.demo([Data(#"{"t":"result","id":"\#(id)","ok":true}"#.utf8)])
        await app.settle()
        #expect(app.sent.count == 3 && app.last["on"] == .array([]) && mac.host.notifyTold.isEmpty)
    }

    @Test func anAnswerThatNeverCameLeavesNothingTakenForTold() async throws {
        let app = try App()
        let mac = try app.add(app.macKey, "Mac")
        await app.looked()
        app.model.notifications.registered(Data([1]))
        app.online(mac)
        await app.settle()
        app.ok = nil
        await app.model.notifications.set(.done, on: true)
        await app.settle()
        // Off again, as the Mac was told before; but it may have taken the switch since.
        await app.model.notifications.set(.done, on: false)
        app.ok = true
        mac.demoDisconnected()
        await app.settle()
        #expect(app.sent.count == 2 && app.model.notifications.waits(for: mac), "it may still notify")
        app.online(mac)
        await app.settle()
        #expect(app.sent.count == 3 && app.last["on"] == .array([]) && !app.model.notifications.waits(for: mac))
    }

    @Test func aMacPairedAgainWhileItIsToldIsToldOnItsNewConnection() async throws {
        let app = try App()
        let old = try app.add(app.macKey, "Mac")
        await app.looked()
        app.model.notifications.registered(Data([1]))
        app.ok = nil
        app.online(old)
        await app.model.notifications.set(.done, on: true)
        await app.settle()
        #expect(app.sent.count == 1)
        let new = try app.add(app.macKey, "Mac", enrollment: 6)
        app.ok = true
        app.online(new)
        await app.settle()
        #expect(app.sent.count == 2 && new.host.notifyTold == [.done])
        #expect(try app.address()["enrollment"] == .integer(6))
    }

    @Test func aRefusalLeavesTheMacUntoldUntilItsNextChannel() async throws {
        let app = try App()
        let mac = try app.add(app.macKey, "Mac")
        await app.looked()
        app.model.notifications.registered(Data([1]))
        app.online(mac)
        await app.settle()
        app.ok = false
        await app.model.notifications.set(.done, on: true)
        await app.settle()
        #expect(app.sent.count == 2 && app.model.notifications.waits(for: mac))
        app.ok = true
        app.online(mac)
        await app.settle()
        #expect(app.sent.count == 3 && !app.model.notifications.waits(for: mac))
    }

    @Test func aLocalMacGetsTheHubsThatPassItsNotificationsOn() async throws {
        let app = try App()
        let mac = try app.add(app.macKey, "Lab")
        let hub = try app.add(P256.Signing.PrivateKey(), "Studio", enrollment: 9)
        await app.looked()
        app.model.notifications.registered(Data([1]))
        await app.model.notifications.set(.done, on: true)
        app.online(mac, #""notify":true,"internet":false,"addrs":["192.168.1.5:1"]"#)
        await app.settle()
        #expect(app.last["on"] == .array([.string("done")]) && app.last["hubs"] == nil)
        // The hub says what it does: the Mac is told anew.
        app.online(hub, #""notify":true,"hub_notify":true,"hub":true,"addrs":["192.168.1.6:2"]"#)
        await app.settle()
        let told = app.sent.filter { $0["hubs"] != nil }
        guard told.count == 1, case .array(let hubs)? = told[0]["hubs"], case .object(let first)? = hubs.first else {
            Issue.record("no hubs"); return
        }
        #expect(first["host"] == .string(Base64URL.encode(hub.host.key.sec1)) && first["addrs"] == .array([.string("192.168.1.6:2")]))
    }

    /// A notification of the Mac's about `session`.
    private func note(_ app: App, _ session: String, enrollment: Int64 = 5, by signer: P256.Signing.PrivateKey? = nil) throws -> NotifyPayload {
        let keys = try #require(app.shelf.keys)
        let host = KeyID(publicKey: app.macKey.publicKey)
        let json = #"{"event":"e","t":\#(unixNow()),"enrollment":\#(enrollment),"s":"\#(session)","reason":"done"}"#
        let message = try Sealed.seal(
            hostID: host, deviceID: app.device.deviceKeys.id, signer: signer ?? app.macKey,
            recipient: P256.KeyAgreement.PrivateKey(rawRepresentation: keys.key).publicKey, payload: Data(json.utf8))
        return try #require(NotifyPayload(["denrei": ["host": host.text, "message": Base64URL.encode(message)]]))
    }

    /// The extension's class, with what it reads in the keychain as the app stores it.
    @Test func theExtensionWritesTheText() throws {
        let before = try NotifyKeys.load()
        defer { if let before { try? before.save() } else { try? Keychain.delete("notify", in: .notify) } }
        let (mac, device) = (P256.Signing.PrivateKey(), KeyID(publicKey: P256.Signing.PrivateKey().publicKey))
        let host = KeyID(publicKey: mac.publicKey)
        let key = P256.KeyAgreement.PrivateKey()
        try NotifyKeys(
            device: device, key: key, locked: false,
            hosts: [host.text: .init(key: mac.publicKey.sec1, name: "Mac", enrollment: 5, on: [.answer])]).save()

        func shown(_ reason: String, event: String) throws -> UNNotificationContent {
            let json = #"{"event":"\#(event)","t":\#(unixNow()),"enrollment":5,"s":"codex:1","title":"Fix it","reason":"\#(reason)"}"#
            let message = try Sealed.seal(
                hostID: host, deviceID: device, signer: mac, recipient: key.publicKey, payload: Data(json.utf8))
            let came = UNMutableNotificationContent()
            came.body = "as it came"
            came.sound = .default
            came.userInfo = ["denrei": ["host": host.text, "message": Base64URL.encode(message)]]
            var content: UNNotificationContent?
            NotificationService().didReceive(
                UNNotificationRequest(identifier: "1", content: came, trigger: nil)) { content = $0 }
            return try #require(content)
        }
        let event = UUID().uuidString
        let first = try shown("approval", event: event)
        #expect(first.title == "Fix it" && first.body != "as it came" && !first.body.isEmpty && first.sound != nil)
        let again = try shown("approval", event: event)
        #expect(again.body == first.body && again.sound == nil && again.interruptionLevel == .passive)
        let off = try shown("done", event: UUID().uuidString)
        #expect(off.title.isEmpty && off.body == "as it came" && off.sound == nil, "this kind is off")
        let unknown = try shown("later", event: UUID().uuidString)
        #expect(unknown.body == "as it came" && unknown.sound != nil)
    }

    @Test func aTapOpensTheSessionItsMacNames() async throws {
        let app = try App()
        let mac = try app.add(app.macKey, "Mac")
        await app.model.notifications.set(.done, on: true)
        app.model.tab = .macs
        let notifications = app.model.notifications
        notifications.tapped(try note(app, "codex:1", enrollment: 4))
        notifications.tapped(try note(app, "codex:1", by: P256.Signing.PrivateKey()))
        notifications.tapped(nil)
        #expect(app.model.openSession == nil && app.model.tab == .macs)
        notifications.tapped(try note(app, "codex:1"))
        #expect(app.model.openSession == OpenTarget(host: mac.id, session: "codex:1"))
        #expect(app.model.tab == .sessions && app.model.onlyHost == mac.id, "how its Mac's connection goes shows meanwhile")
        #expect(app.model.takeOpenSession() == nil && app.model.openSession != nil, "not listed yet")
        mac.demo([Data(#"{"t":"welcome","clock":1,"host":{"name":"Mac","version":"1"},"sessions":[{"id":"codex:1","agent":"codex","cwd":"/src/a","rc":true,"status":"active","turn":"idle"}]}"#.utf8)])
        #expect(app.model.takeOpenSession()?.session.id == "codex:1")
        #expect(app.model.openSession == nil && app.model.onlyHost == nil, "the list has every Mac's again")
    }

    @Test func newSessionOfAnotherMacKeepsWhatIsWritten() async throws {
        let app = try App()
        let one = try app.add(app.macKey, "One"), two = try app.add(P256.Signing.PrivateKey(), "Two")
        for mac in [one, two] {
            mac.demo([Data(#"{"t":"welcome","clock":1,"host":{"name":"Mac","version":"1"},"sessions":[]}"#.utf8)])
        }
        let first = one.newSession()
        first.prompt = "Fix the tests"
        let second = first.move(to: two)
        #expect(second.host === two && second.prompt == "Fix the tests")
        // The other has something of its own: each keeps what it has.
        first.closed(locked: false)
        let third = one.newSession()
        #expect(third !== first && third.prompt.isEmpty)
        third.prompt = "Something else"
        #expect(third.move(to: two) === second && second.prompt == "Fix the tests")
        third.closed(locked: false)
        #expect(one.newSession() === third && third.prompt == "Something else")
    }

    @Test func theSessionOnTheScreenHasNoNotifications() async throws {
        let app = try App()
        let mac = try app.add(app.macKey, "Mac")
        await app.model.notifications.set(.done, on: true)
        let (one, two) = (try note(app, "codex:1"), try note(app, "codex:2"))
        let stray = try #require(NotifyPayload(["denrei": ["host": mac.id, "message": "AAAA"]]))
        app.phone.list = [("1", one), ("2", two), ("3", stray)]
        let notifications = app.model.notifications
        notifications.opened(host: mac.id, session: "codex:1")
        await app.settle()
        #expect(app.phone.list.map(\.id) == ["2", "3"])
        #expect(!notifications.shows(one) && notifications.shows(two) && notifications.shows(stray) && notifications.shows(nil))
        // The next session's screen came before the first one's left.
        notifications.opened(host: mac.id, session: "codex:2")
        notifications.closed(host: mac.id, session: "codex:1")
        #expect(notifications.shows(one) && !notifications.shows(two))
        notifications.closed(host: mac.id, session: "codex:2")
        #expect(notifications.shows(two))
        app.model.remove(mac)
        await app.settle()
        #expect(app.phone.list.isEmpty && app.shelf.keys?.hosts.isEmpty == true)
    }

    @Test func aKeyThatCantBeReadIsntReplaced() async throws {
        let app = try App()
        app.shelf.unreadable = true
        let mac = try app.add(app.macKey, "Mac")
        await app.looked()
        app.model.notifications.registered(Data([1]))
        app.online(mac)
        await app.model.notifications.set(.done, on: true)
        await app.settle()
        #expect(app.shelf.keys == nil && app.model.notifications.waits(for: mac), "no address without a key to seal to")
        app.shelf.unreadable = false
        await app.looked()
        #expect(app.shelf.keys != nil && !app.model.notifications.waits(for: mac))
    }
}
