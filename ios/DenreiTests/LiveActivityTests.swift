import AppIntents
import DenreiKit
import Foundation
import Testing
@testable import Denrei

@MainActor
struct LiveActivityAppTests {
    /// Stop acts on the Mac: on a locked device, iOS asks for Face ID or the passcode first.
    @Test func stopNeedsTheDeviceUnlocked() {
        #expect(StopTurnIntent.authenticationPolicy == .requiresAuthentication)
    }

    @Test func aNewActivityShowsTheSessionAsTheChannelHasIt() throws {
        let t = SessionModelTests()
        let model = SessionModel(summary: try t.summary(turn: "running", lastSeq: 0))
        try model.apply(t.event(1, at: 1_765_700_000_000, #""kind":"turn.updated","state":"running","gen":7,"origin":"device""#), live: true)
        let now = Date(timeIntervalSince1970: 1_765_700_100)
        try model.apply(t.event(2, at: 1_765_700_010_000, #""kind":"tool.started","tool_use_id":"t1","name":"Bash","summary":"ls","input":{}"#), live: true)
        try model.apply(t.event(3, at: 1_765_700_020_000, #""kind":"tool.started","tool_use_id":"t2","name":"Read","summary":"x","input":{}"#), live: true)
        try model.apply(t.event(4, at: 1_765_700_030_000, #""kind":"tool.finished","tool_use_id":"t2","ok":true"#), live: true)
        let minimal = LiveActivities.content(of: model, standard: false, now: now)
        #expect(minimal.state == .running && minimal.gen == 7 && minimal.started == 1_765_700_000)
        // Since the turn started, as the Mac counts it; the tool only at `standard`.
        #expect(minimal.since == 1_765_700_000 && minimal.dir == nil && minimal.tool == nil && minimal.agent == "claude")
        let standard = LiveActivities.content(of: model, standard: true, now: now)
        #expect(standard.dir == "w" && standard.tool == "Bash")
        // The turn ended: nothing to stop, and idle since then.
        try model.apply(t.event(5, at: 1_765_700_050_000, #""kind":"turn.updated","state":"idle","gen":7,"origin":"device""#), live: true)
        let idle = LiveActivities.content(of: model, standard: true, now: now)
        #expect(idle.state == .idle && idle.gen == nil && !idle.stoppable && idle.since == 1_765_700_050 && idle.tool == nil)
        #expect(model.currentTool == nil)
    }

    @Test func pairedAgainEachActivityIsGivenAgainAndOldEndsAreLetGo() throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: "denrei-live-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        var a = LiveActivities.Record(activity: "A", host: "h", session: "s", ref: "r1")
        a.refTaken = true
        a.gen = 4
        a.acked = 4
        a.commandID = "cmd-a"
        a.tokenCommandIDs = ["cmd-old", "cmd-a"]
        var old = LiveActivities.Record(activity: "B", host: "h", session: "t")
        old.ending = true
        old.endedAt = unixNow() - LiveActivities.endFor - 60
        try JSONEncoder().encode(["A": a, "B": old]).write(to: dir.appending(path: "live-activities.json"))
        let live = LiveActivities(directory: dir)
        // A late refusal of an earlier token's command still ends it.
        #expect(live.late(CommandResult(commandID: "cmd-old", ok: false, code: "busy", message: nil), host: "h"))
        #expect(live.records["A"] != nil, "not an end")
        live.pairedAgain(host: "h")
        let again = try #require(live.records["A"])
        #expect(again.pending && again.acked == 0 && again.address == nil && again.commandID == nil)
        #expect(again.refTaken == true && again.ref == "r1", "the reference the host took isn't sent again")
        // An end the host hasn't taken in 8 hours is let go.
        #expect(live.records["B"] == nil)
        #expect(live.late(CommandResult(commandID: "cmd-old", ok: false, code: "ended", message: nil), host: "h"))
        #expect(live.records["A"] == nil)
    }

    @Test func aSealedResultAfterCatchingUpGoesToItsActivity() throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: "denrei-live-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        var a = LiveActivities.Record(activity: "A", host: "h", session: "s")
        a.gen = 4
        a.commandID = "cmd-a"
        var b = LiveActivities.Record(activity: "B", host: "h", session: "t")
        b.gen = 5
        b.commandID = "cmd-b"
        try JSONEncoder().encode(["A": a, "B": b]).write(to: dir.appending(path: "live-activities.json"))
        let live = LiveActivities(directory: dir)

        var ok = CommandResult(commandID: "cmd-a", ok: true, code: nil, message: nil)
        ok.data = .object(["gen": .integer(4)])
        #expect(!live.late(ok, host: "other"), "another host's")
        #expect(live.late(ok, host: "h"))
        #expect(live.records["A"]?.acked == 4 && live.records["A"]?.pending == false)
        // A refusal that ends it.
        #expect(live.late(CommandResult(commandID: "cmd-b", ok: false, code: "no_session", message: nil), host: "h"))
        #expect(live.records["B"] == nil)
        // The result of an earlier sealed end settles it too.
        var c = LiveActivities.Record(activity: "C", host: "h", session: "u")
        c.ending = true
        c.endCommandIDs = ["end-1", "end-2"]
        try JSONEncoder().encode(["C": c]).write(to: dir.appending(path: "live-activities.json"))
        let ending = LiveActivities(directory: dir)
        #expect(ending.late(CommandResult(commandID: "end-1", ok: true, code: nil, message: nil), host: "h"))
        #expect(ending.records["C"] == nil)
        // Not an activity's: the outbox's.
        #expect(!live.late(CommandResult(commandID: "cmd-x", ok: true, code: nil, message: nil), host: "h"))
    }

    @Test func linksOpenWhatTheyName() throws {
        let open = LiveActivityLinks.open("0B8F-2c")
        #expect(LiveActivityLinks.activity(in: open) == "0B8F-2c")
        #expect(LiveActivityLinks.activity(in: URL(string: "denrei://activity?id=a%20b")!) == nil)
        #expect(LiveActivityLinks.activity(in: URL(string: "denrei://pair?x=1")!) == nil)
        let session = LiveActivityLinks.session(host: "h1", session: "claude:1")
        let read = try #require(LiveActivityLinks.session(in: session))
        #expect(read.host == "h1" && read.session == "claude:1")
    }

    @Test func onlyItsHostAcknowledgesAnActivitysAddress() throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: "denrei-live-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        var record = LiveActivities.Record(activity: "A", host: "h", session: "s")
        #expect(record.pending, "no address yet")
        record.gen = 3
        #expect(record.pending)
        record.acked = 3
        #expect(!record.pending)
        record.ending = true
        #expect(!record.pending)
        let stored = try JSONDecoder().decode(LiveActivities.Record.self, from: JSONEncoder().encode(record))
        #expect(stored == record)
    }
}
