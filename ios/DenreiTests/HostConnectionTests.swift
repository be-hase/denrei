import CryptoKit
import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// What a host shows while it connects, once it is connected and when connecting fails, from what
/// the device core says of it (docs/spec/04-transport.md#choosing-a-path).
@MainActor
struct HostConnectionTests {
    private static let welcome = #"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1"}}"#

    /// A connection whose device core only keeps what it is told.
    private func connection() -> (HostConnection, FakeDevice) {
        let connection = FakeHosts().connection, device = FakeDevice()
        connection.device = device
        return (connection, device)
    }

    private func online(_ connection: HostConnection, _ fields: String = #""path":"local""#) {
        connection.link("online", fields)
        connection.heard(link: 1, "welcome", Data(Self.welcome.utf8))
        connection.heard(link: 1, "msg", Data(#"{"t":"caught_up"}"#.utf8))
    }

    private func why(_ connection: HostConnection) -> String {
        if case .failed(let why) = connection.state { why } else { "" }
    }

    @Test func theChannelShowsItsPath() async throws {
        let hosts = FakeHosts()
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: Data(Self.welcome.utf8))
        let connection = hosts.connection
        hosts.reach(daemon)
        connection.start()
        #expect(await eventually { connection.state == .online })
        #expect(connection.path == .local && connection.note == nil)
        connection.stop()
        #expect(connection.path == nil && connection.state == .offline)
        // Again, on a channel of its own.
        connection.start()
        #expect(await eventually { connection.state == .online && daemon.count == 2 })
        await connection.stop()?.value
        #expect(await eventually { daemon.ended(1) })
    }

    @Test func itShowsAsConnectedWithWhatTheChannelBeginsWith() {
        let (connection, device) = connection()
        connection.start()
        #expect(device.told("connect").count == 1 && connection.state == .connecting)
        connection.link("online", #""path":"local""#)
        #expect(connection.state == .connecting && connection.path == nil)
        connection.heard(link: 1, "welcome", Data(Self.welcome.utf8))
        #expect(connection.state == .online && connection.path == .local && !connection.caughtUp)
        // Moved to another path meanwhile: still connected.
        connection.link("online", #""path":"internet","pair":"a b","hub":"Mini""#)
        #expect(connection.state == .online && connection.path == .internet("a b") && connection.throughHub == "Mini")
        connection.link("online", #""path":"local""#)
        #expect(connection.path == .local && connection.throughHub == nil)
    }

    @Test func aKeptChannelGoesOnWithoutAWelcome() {
        let (connection, device) = connection()
        connection.start()
        online(connection)
        var caughtUp: [Bool] = []
        connection.caughtUpHook = { caughtUp.append($0) }
        connection.stop(keep: true)
        #expect(connection.state == .offline && device.told("disconnect").last?["keep"] == .bool(true))
        connection.start()
        // What it still says of before the stop isn't of this start.
        connection.link("online", #""path":"local""#)
        connection.heard(link: 1, "resumed", Data("{}".utf8))
        #expect(connection.state == .connecting && caughtUp.isEmpty)
        connection.link("offline")
        connection.link("online", #""path":"local""#)
        connection.heard(link: 1, "resumed", Data("{}".utf8))
        #expect(connection.state == .online && caughtUp == [false] && connection.welcomes == 1)
    }

    @Test func anUnansweredAttemptSaysSoAndFails() {
        let (connection, device) = connection()
        connection.start()
        connection.link("connecting", #""progress":"offered""#)
        #expect(connection.note == "Asking the Mac over the internet…")
        connection.link("connecting", #""progress":"no_answer_yet""#)
        #expect(connection.note?.contains("didn't answer yet") == true && connection.state == .connecting)
        connection.link("failed", #""error":{"code":"no_answer"}"#)
        #expect(why(connection).contains("The Mac didn't answer"))
        #expect(connection.note == nil && connection.path == nil)
        // The user need not wait for the next try.
        connection.connectNow()
        #expect(device.told("connect").count == 2)
    }

    @Test func anAnswerThatDoesntOpenSuggestsAnotherNetwork() {
        let (connection, _) = connection()
        connection.start()
        connection.link("connecting", #""progress":"answered""#)
        #expect(connection.note?.contains("answered") == true)
        connection.link("failed", #""error":{"code":"no_direct_path","detail":"not_connected"}"#)
        #expect(why(connection).contains("Personal Hotspot"))
    }

    @Test(arguments: [("aborted", true), ("channel", false)])
    func onlyARefusedDeviceIsToldToPairAgain(code: String, refused: Bool) {
        let (connection, _) = connection()
        connection.start()
        connection.link("failed", #""error":{"code":"\#(code)","why":"no"}"#)
        #expect(why(connection).contains("pair again") == refused && connection.refused == refused)
    }

    @Test func theMacsWordOnWhichSideToUpdateStays() {
        let (connection, _) = connection()
        connection.start()
        connection.link("failed", #""error":{"code":"outdated","side":"mac"}"#)
        #expect(connection.outdated == .mac && !connection.refused)
        connection.link("connecting")
        connection.link("failed", #""error":{"code":"not_found"}"#)
        #expect(connection.outdated == .mac)
        connection.link("connecting")
        online(connection)
        #expect(connection.outdated == nil)
    }

    @Test func aMacWithNothingToFindItByIsNotTriedAgain() async throws {
        let hosts = FakeHosts()
        let bare = PairedHost(key: hosts.hostKey.publicKey, name: "mac", boxKey: hosts.hostBox.publicKey, discoveryKey: nil,
                              enrollment: 1_765_600_000_000)
        let connection = hosts.connection
        hosts.reach(bare)
        connection.start()
        #expect(await eventually { why(connection).contains("Pair this Mac again") })
        #expect(!connection.looksAround)
    }

    @Test func theWayDrawnIsTheOneThatFailed() {
        let (connection, _) = connection()
        connection.start()
        #expect(connection.route == nil, "not tried yet")
        connection.link("failed", #""error":{"code":"hub_unreachable"},"hub":"Studio","hub_id":"h2""#)
        let onward = Route(hub: "Studio", over: .internet, live: false, broke: .onward)
        #expect(connection.route == onward)
        connection.link("connecting")
        #expect(connection.route == onward, "as the reason, while it is tried again")
        connection.link("failed", #""error":{"code":"outdated","side":"mac"}"#)
        connection.link("failed", #""error":{"code":"not_found"}"#)
        #expect(connection.route?.broke == .mac, "the Mac's own word stays, as in the reason")
        online(connection)
        #expect(connection.route?.live == true && connection.route?.broke == nil)
    }

    @Test func aMacThatIsOffStaysNotConnectedWhileItIsTriedAgain() {
        let (connection, device) = connection()
        #expect(connection.away)
        connection.start()
        #expect(!connection.away && connection.looksAround)
        connection.link("failed", #""error":{"code":"not_found"},"gave_up":false"#)
        #expect(connection.away && !connection.gaveUp && connection.looksAround)
        connection.link("connecting")
        #expect(connection.state == .connecting && connection.away)
        guard case .failed(let why) = connection.shown else { Issue.record("why it failed goes on showing"); return }
        #expect(!why.isEmpty)
        connection.link("failed", #""error":{"code":"not_found"},"gave_up":true"#)
        #expect(connection.away && connection.gaveUp && !connection.looksAround, "nothing is looked for until it is asked to")
        connection.connectNow()
        #expect(device.told("connect").count == 2)
        connection.link("connecting")
        #expect(!connection.away && !connection.gaveUp && connection.looksAround)
        online(connection)
        #expect(!connection.away && connection.version != nil)
        // What was there goes on by itself.
        connection.link("connecting")
        #expect(!connection.away)
    }

    @Test func aCommandWaitsForItsResultOverABreakOfAKeptChannel() async throws {
        let (connection, device) = connection()
        connection.start()
        online(connection)
        let sending = Task { try await connection.send(.turnStop(session: "claude:a")) }
        #expect(await eventually { device.told("send").count == 1 })
        let id = try #require(device.told("send").first?["id"])
        guard case .string(let id) = id else { return }
        connection.heard(link: 1, "sent", Data(#"{"id":"\#(id)"}"#.utf8))
        connection.heard(link: 1, "state", Data(#"{"state":"failed","kept":true,"error":{"code":"disconnected"}}"#.utf8))
        connection.link("connecting")
        connection.link("online", #""path":"local""#)
        connection.heard(link: 1, "resumed", Data("{}".utf8))
        connection.heard(link: 1, "msg", Data(#"{"t":"result","id":"\#(id)","ok":true}"#.utf8))
        #expect(try await sending.value.ok)
        // One whose channel is lost isn't answered any more.
        let lost = Task { try await connection.send(.turnStop(session: "claude:a")) }
        #expect(await eventually { device.told("send").count == 2 })
        connection.link("failed", #""error":{"code":"disconnected"}"#)
        await #expect(throws: ConnectionFailed.disconnected) { try await lost.value }
    }

    @Test func aCommandGivenUpBeforeTheCoreSaidItWentMayHaveRun() async throws {
        let (connection, device) = connection()
        // What comes after the stop decides: it went, it was taken back, or it was even answered.
        for (n, came) in ["sent", "not_sent", "result", nil].enumerated() {
            connection.start()
            online(connection)
            var went = false
            let sending = Task { try await connection.send(.turnStop(session: "claude:a"), handedOff: { went = true }) }
            #expect(await eventually { device.told("send").count == n + 1 })
            guard case .string(let id)? = device.told("send").last?["id"] else { return }
            connection.stop(keep: true)
            #expect(device.told("cancel").last?["id"] == .string(id) && !went)
            switch came {
            case "result": connection.heard(link: 1, "msg", Data(#"{"t":"result","id":"\#(id)","ok":true}"#.utf8))
            case let came?: connection.heard(link: 1, came, Data(#"{"id":"\#(id)","error":{"code":"cancelled"}}"#.utf8))
            case nil: break
            }
            await #expect(throws: ConnectionFailed.closed) { try await sending.value }
            #expect(went == (came != "not_sent"), "\(came ?? "nothing")")
            connection.link("offline")
        }
    }

    @Test func aStopSendsTheOutboxFirstUnlessItIsStartedAgain() async throws {
        let (connection, device) = connection()
        let outbox = Outbox(url: URL.temporaryDirectory.appending(path: "outbox-\(UUID().uuidString).json"))
        connection.outbox = outbox
        connection.start()
        online(connection)
        func add(_ id: String) throws {
            _ = try outbox.add(OutboxEntry(
                command: Command(.turnStop(session: "claude:a"), commandID: id), host: connection.id, session: "claude:a",
                summary: "Stop"))
        }
        try add("one")
        let stopping = connection.stop(sendOutbox: true, keep: true)
        #expect(connection.state == .offline)
        #expect(await eventually { device.told("send").count == 1 })
        #expect(device.told("disconnect").isEmpty)
        // Back before it was done: the same channel goes on, with nothing said to the core.
        connection.start()
        #expect(connection.state == .online && device.told("connect").count == 1)
        await stopping?.value
        #expect(device.told("disconnect").isEmpty)
        // This time to its end: what it still had to send went, and then the channel is let go.
        let again = connection.stop(sendOutbox: true, keep: true)
        #expect(await eventually { device.told("send").count >= 2 })
        connection.heard(link: 1, "msg", Data(#"{"t":"result","id":"one","command_id":"one","ok":true}"#.utf8))
        #expect(await eventually { device.told("disconnect").count == 1 })
        connection.link("offline")
        await again?.value
        #expect(outbox.entries.isEmpty)
    }

    @Test func whatAnEarlierPairingsLinkSaysIsPassedOver() {
        let host = FakeHosts().connection.host
        let connection = HostConnection(host: host, device: FakeDevice(), earlierLinks: 3)
        connection.start()
        connection.heard(link: 3, "state", Data(#"{"state":"failed","kept":false,"error":{"code":"not_found"}}"#.utf8))
        #expect(connection.state == .connecting)
        connection.heard(link: 4, "state", Data(#"{"state":"failed","kept":false,"error":{"code":"not_found"}}"#.utf8))
        #expect(why(connection) != "")
    }

    /// The core reads what the app has stored of a Mac, and gives all of it back.
    @Test func theCoreKeepsAMacAsItIsStored() throws {
        let hosts = FakeHosts()
        var host = hosts.connection.host
        host.lastAddress = "192.0.2.1:7400"
        host.notifyOn = [.answer]
        host.hubLinkOff = true
        let store = HostStore(url: URL.temporaryDirectory.appending(path: UUID().uuidString).appending(path: "hosts.json"),
                              secrets: MemorySecrets())
        #expect(store.save([host]))
        let list = HostList(store)
        let device = try #require(Device(keys: hosts.device.deviceKeys, hosts: list, gateway: nil, events: hosts))
        guard case .array(let kept)? = device.call("hosts") else { Issue.record("no list"); return }
        #expect(kept.compactMap(PairedHost.init).map(\.inJSON) == [host.inJSON])
        // What the user chooses is stored with it.
        #expect(device.call("hub_link", ["host": host.id.text, "on": true]) == .bool(true))
        host.hubLinkOff = false
        #expect(device.call("rename", ["host": host.id.text, "name": " Work Mac "]) == .bool(true))
        host.alias = "Work Mac"
        #expect(list.all.map(\.inJSON) == [host.inJSON] && store.load().map(\.inJSON) == [host.inJSON])
        #expect(list.all.first?.shownName == "Work Mac")
        #expect(device.call("rename", ["host": host.id.text, "name": ""]) == .bool(true))
        #expect(store.load().first?.shownName == host.name)
    }

    /// The user's name for a Mac is asked of the core, and shows where the Mac's own did.
    @Test func aMacIsShownByTheNameTheUserGaveIt() throws {
        let device = FakeDevice()
        var host = FakeHosts().connection.host
        let connection = HostConnection(host: host, device: device)
        connection.start()
        connection.heard(link: 1, "state", Data(#"{"state":"failed","kept":false,"error":{"code":"timeout","step":"mac"}}"#.utf8))
        let before = why(connection)
        #expect(connection.rename("Work Mac"))
        #expect(device.told("rename") == [["host": .string(connection.id), "name": .string("Work Mac")]])
        host.alias = "Work Mac"
        connection.stored(host)
        #expect(connection.hostName == "Work Mac")
        // Why the last try failed names it too, if it named the Mac at all.
        #expect(why(connection) == before.replacing(host.name, with: "Work Mac"))
        // So does the hub it was tried through.
        connection.heard(link: 1, "state", Data(#"{"state":"failed","kept":false,"hub":"Mini","hub_id":"m1","error":{"code":"timeout","step":"mac"}}"#.utf8))
        // Not another Mac of the same name.
        connection.renamed("m2", to: "Other")
        #expect(connection.triedHub == "Mini")
        connection.renamed("m1", to: "Hub")
        #expect(connection.triedHub == "Hub")
        connection.heard(link: 1, "state", Data(#"{"state":"failed","kept":false,"error":{"code":"timeout","step":"mac"}}"#.utf8))
        host.alias = nil
        connection.stored(host)
        #expect(connection.hostName == host.name && why(connection) == before)
    }
}
