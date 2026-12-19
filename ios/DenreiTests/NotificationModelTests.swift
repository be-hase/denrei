import CryptoKit
import DenreiKit
import Foundation
import Testing
import UserNotifications
@testable import Denrei

/// The app's side of notifications: the device outbox goes out over the next channel, and
/// the preferences reach each Mac (docs/spec/08-notifications.md).
@MainActor
struct NotificationModelTests {
    let dir = FileManager.default.temporaryDirectory.appending(path: "denrei-app-notify-\(UUID().uuidString)")
    let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1"}}"#.utf8)

    func connected(_ hosts: FakeHosts, _ daemon: LoopbackDaemon) {
        let endpoint = daemon.endpoint
        hosts.connection.connect = { host, keys, hello, _ throws(ConnectionError) in
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, at: endpoint)
        }
    }

    func entry(_ id: String, host: String, createdMS: Int64, n: Int64) throws -> OutboxEntry {
        let command = Command(
            .approvalDecide(session: "claude:1", n: n, decision: .deny, digest: "ZGlnZXN0"), id: id, commandID: id,
            sentAt: Date(timeIntervalSince1970: TimeInterval(createdMS) / 1000))
        return try OutboxEntry(command: command, host: host, session: "claude:1", summary: "Deny Bash", approval: n)
    }

    /// Only a notification this app posted opens the session its `userInfo` names: a remote
    /// one could name any.
    @Test func onlyThisAppsOwnNotificationsNameTheSessionToOpen() throws {
        defer { try? FileManager.default.removeItem(at: dir) }
        let notifier = Notifier(
            outbox: Outbox(url: dir.appending(path: "outbox.json")), records: AlertRecords(directory: dir.appending(path: "alerts")),
            center: nil)
        let target = OpenTarget(host: "h", session: "claude:1")
        func request(_ id: String) -> UNNotificationRequest {
            let content = UNMutableNotificationContent()
            content.body = "x"
            content.userInfo = target.userInfo
            return UNNotificationRequest(identifier: id, content: content, trigger: nil)
        }
        #expect(notifier.target(of: request("\(Notifier.outboxID)c1")) == target)
        #expect(notifier.target(of: request("\(Notifier.liveID)0190")) == target)
        for id in ["9B3A7C1E-0000-4000-8000-000000000000", "denrei.other.1", "x.denrei.outbox.1"] {
            #expect(notifier.target(of: request(id)) == nil, "\(id)")
        }
    }

    @Test func theOutboxGoesOutAfterCaughtUpAndLeavesWithItsResult() async throws {
        let hosts = FakeHosts()
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true)
        let outbox = Outbox(url: dir.appending(path: "outbox.json"))
        let now = Date.now.unixMilliseconds
        #expect(try outbox.add(entry("fresh", host: hosts.connection.id, createdMS: now, n: 4)))
        #expect(try outbox.add(entry("old", host: hosts.connection.id, createdMS: now - OutboxEntry.staleAfter - 1000, n: 3)))
        #expect(try outbox.add(entry("other", host: "another-host", createdMS: now, n: 4)))
        hosts.connection.outbox = outbox
        connected(hosts, daemon)
        hosts.connection.start()
        defer { hosts.connection.stop() }
        #expect(await eventually { !outbox.entries.contains { $0.commandID == "fresh" } })
        let sent = daemon.commands(on: 0, op: "approval.decide")
        #expect(sent.count == 1 && sent.first?["command_id"] == .string("fresh") && sent.first?["id"] == .string("fresh"))
        #expect(sent.first?["digest"] == .string("ZGlnZXN0"))
        // Too old to send without asking, and another Mac's: still there.
        #expect(outbox.entries.map(\.commandID) == ["old", "other"])
    }

    @Test func theResultOfASealedCommandSettlesItsEntry() async throws {
        // A command sent as a push: its result comes after `caught_up`, by `command_id` only.
        let hosts = FakeHosts()
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true,
            afterCaughtUp: [Data(#"{"t":"result","command_id":"pushed","ok":true}"#.utf8)])
        let outbox = Outbox(url: dir.appending(path: "outbox.json"))
        let now = Date.now.unixMilliseconds
        #expect(try outbox.add(entry("pushed", host: hosts.connection.id, createdMS: now - OutboxEntry.staleAfter - 1000, n: 4)))
        hosts.connection.outbox = outbox
        connected(hosts, daemon)
        hosts.connection.start()
        defer { hosts.connection.stop() }
        #expect(await eventually { outbox.entries.isEmpty })
        #expect(daemon.commands(on: 0, op: "approval.decide").isEmpty)
    }

    @Test func aRefusalOrAMessageReachesTheUserAndNothingIsRetried() async throws {
        let hosts = FakeHosts()
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true,
            afterCaughtUp: [
                Data(#"{"t":"result","command_id":"changed","ok":false,"code":"changed","message":"the request changed"}"#.utf8),
                Data(#"{"t":"result","command_id":"stop","ok":true,"message":"nothing is running"}"#.utf8),
                Data(#"{"t":"result","command_id":"quiet","ok":true}"#.utf8),
            ])
        let outbox = Outbox(url: dir.appending(path: "outbox.json"))
        let old = Date.now.unixMilliseconds - OutboxEntry.staleAfter - 1000
        for (id, n) in [("changed", Int64(4)), ("stop", 5), ("quiet", 6)] {
            #expect(try outbox.add(entry(id, host: hosts.connection.id, createdMS: old, n: n)))
        }
        var told: [(String, CommandResult)] = []
        hosts.connection.outbox = outbox
        hosts.connection.outboxSettled = { entry, result in told.append((entry.commandID, result)) }
        connected(hosts, daemon)
        hosts.connection.start()
        defer { hosts.connection.stop() }
        #expect(await eventually { outbox.entries.isEmpty })
        #expect(told.map(\.0) == ["changed", "stop"])
        #expect(told.first?.1.code == "changed" && told.last?.1.message?.english == "nothing is running")
        #expect(daemon.commands(on: 0, op: "approval.decide").isEmpty)
    }

    @Test func leavingTheForegroundTellsTheMacBeforeTheChannelCloses() async throws {
        let hosts = FakeHosts()
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true)
        connected(hosts, daemon)
        hosts.connection.start()
        // In the foreground once caught up, said at once.
        #expect(await eventually { daemon.commands(on: 0, op: "app.state").count == 1 })
        #expect(daemon.commands(on: 0, op: "app.state").first?["foreground"] == .bool(true))
        await hosts.connection.stop()?.value
        #expect(await eventually { daemon.ended(0) })
        let states = daemon.commands(on: 0, op: "app.state").map { $0["foreground"] }
        #expect(states == [.bool(true), .bool(false)])
    }

    @Test func preferencesGoToTheMacWhenItStoredOthers() async throws {
        let hosts = FakeHosts()
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true)
        var wanted = NotificationPrefs()
        wanted.turn = .all
        wanted.quiet = .init(start: 1320, end: 420, utcOffset: 32400)
        var stored: NotificationPrefs?
        hosts.connection.preferences = { (wanted, stored) }
        hosts.connection.preferencesStored = { stored = $0 }
        connected(hosts, daemon)
        hosts.connection.start()
        defer { hosts.connection.stop() }
        #expect(await eventually { stored == wanted })
        let sent = daemon.commands(on: 0, op: "push.prefs")
        #expect(sent.count == 1)
        guard case .object(let prefs)? = sent.first?["prefs"] else {
            Issue.record("no prefs")
            return
        }
        #expect(prefs["turn"] == .string("all"))
        #expect(prefs["quiet"] == .object(["start": .integer(1320), "end": .integer(420), "utc_offset": .integer(32400)]))
        // Stored: not sent again.
        hosts.connection.sendPreferences()
        try await Task.sleep(for: .milliseconds(200))
        #expect(daemon.commands(on: 0, op: "push.prefs").count == 1)
    }

    @Test func preferencesTheMacDidntConfirmGoAgain() async throws {
        let hosts = FakeHosts()
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true, barePrefs: 1)
        var wanted = NotificationPrefs()
        wanted.turn = .all
        var stored: NotificationPrefs?
        hosts.connection.preferences = { (wanted, stored) }
        hosts.connection.preferencesStored = { stored = $0 }
        connected(hosts, daemon)
        hosts.connection.start()
        defer { hosts.connection.stop() }
        // An ok without the preferences stored isn't taken as stored: they go again.
        #expect(await eventually { stored == wanted })
        #expect(daemon.commands(on: 0, op: "push.prefs").count == 2)
    }

    @Test func leavingTheForegroundSendsWhatWaitsInTheOutbox() async throws {
        let hosts = FakeHosts()
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true)
        let outbox = Outbox(url: dir.appending(path: "outbox.json"))
        hosts.connection.outbox = outbox
        connected(hosts, daemon)
        hosts.connection.start()
        #expect(await eventually { daemon.commands(on: 0, op: "app.state").count == 1 })
        // Arrived while the channel was up, not sent yet.
        #expect(try outbox.add(entry("late", host: hosts.connection.id, createdMS: Date.now.unixMilliseconds, n: 4)))
        await hosts.connection.stop(sendOutbox: true)?.value
        let states = daemon.commands(on: 0, op: "app.state").map { $0["foreground"] }
        #expect(states == [.bool(true), .bool(false)])
        #expect(daemon.commands(on: 0, op: "approval.decide").first?["command_id"] == .string("late"))
        #expect(outbox.entries.isEmpty)
    }

    @Test func aCommandTooLongForAChannelDoesntHoldUpTheRest() async throws {
        let hosts = FakeHosts()
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true)
        let outbox = Outbox(url: dir.appending(path: "outbox.json"))
        let now = Date.now.unixMilliseconds
        let long = Command(
            .approvalDecide(session: "claude:1", n: 3, decision: .deny, reason: String(repeating: "x", count: 300_000),
                            digest: "ZGlnZXN0"),
            id: "long", commandID: "long", sentAt: Date(timeIntervalSince1970: TimeInterval(now) / 1000))
        #expect(try outbox.add(OutboxEntry(command: long, host: hosts.connection.id, session: "claude:1", summary: "Deny Bash", approval: 3)))
        #expect(try outbox.add(entry("next", host: hosts.connection.id, createdMS: now, n: 4)))
        var told: [(String, CommandResult)] = []
        hosts.connection.outbox = outbox
        hosts.connection.outboxSettled = { entry, result in told.append((entry.commandID, result)) }
        connected(hosts, daemon)
        hosts.connection.start()
        defer { hosts.connection.stop() }
        #expect(await eventually { outbox.entries.isEmpty })
        #expect(daemon.commands(on: 0, op: "approval.decide").map { $0["command_id"] } == [.string("next")])
        #expect(told.map(\.0) == ["long"] && told.first?.1.code == "too_large")
    }

    @Test func quietHoursGoInTheCurrentOffset() {
        let defaults = UserDefaults(suiteName: "denrei-test-\(UUID().uuidString)")!
        let settings = Settings(defaults: defaults)
        var prefs = NotificationPrefs()
        prefs.quiet = .init(start: 1320, end: 420, utcOffset: 0)
        settings.notificationPrefs = prefs
        let tokyo = TimeZone(identifier: "Asia/Tokyo")!
        #expect(settings.prefsToSend(timeZone: tokyo).quiet == .init(start: 1320, end: 420, utcOffset: 32400))
        prefs.quiet = .init(start: 600, end: 600, utcOffset: 0)
        settings.notificationPrefs = prefs
        #expect(settings.prefsToSend(timeZone: tokyo).quiet == nil)
        settings.setPrefsSent(prefs, to: "h")
        #expect(settings.prefsSent(to: "h") == prefs && settings.prefsSent(to: "other") == nil)
    }
}
