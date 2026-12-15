import Foundation
import RCAKit
import Testing
@testable import RCA

@MainActor
struct LiveActivityAppTests {
    @Test func aNewActivityShowsTheSessionAsTheChannelHasIt() throws {
        let t = SessionModelTests()
        let model = SessionModel(summary: try t.summary(turn: "running", lastSeq: 0))
        try model.apply(t.event(1, at: 1_765_700_000_000, #""kind":"turn.updated","state":"running","gen":7,"origin":"device""#), live: true)
        let now = Date(timeIntervalSince1970: 1_765_700_100)
        let minimal = LiveActivities.content(of: model, standard: false, now: now)
        #expect(minimal.state == .running && minimal.gen == 7 && minimal.started == 1_765_700_000)
        #expect(minimal.since == 1_765_700_100 && minimal.dir == nil && minimal.agent == "claude")
        #expect(LiveActivities.content(of: model, standard: true, now: now).dir == "w")
        // The turn ended: nothing to stop.
        try model.apply(t.event(2, at: 1_765_700_050_000, #""kind":"turn.updated","state":"idle","gen":7,"origin":"device""#), live: true)
        let idle = LiveActivities.content(of: model, standard: false, now: now)
        #expect(idle.state == .idle && idle.gen == nil && !idle.stoppable)
    }

    @Test func linksOpenWhatTheyName() throws {
        let open = LiveActivityLinks.open("0B8F-2c")
        #expect(LiveActivityLinks.activity(in: open) == "0B8F-2c")
        #expect(LiveActivityLinks.activity(in: URL(string: "rca://activity?id=a%20b")!) == nil)
        #expect(LiveActivityLinks.activity(in: URL(string: "rca://pair?x=1")!) == nil)
        let session = LiveActivityLinks.session(host: "h1", session: "claude:1")
        let read = try #require(LiveActivityLinks.session(in: session))
        #expect(read.host == "h1" && read.session == "claude:1")
    }

    @Test func onlyItsHostAcknowledgesAnActivitysAddress() throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: "rca-live-\(UUID().uuidString)")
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
