import Foundation
import RCAKit
import Testing
@testable import RCA

@MainActor
struct SessionModelTests {
    let sid = "claude:a"

    func summary(turn: String = "idle", status: String = "active", lastSeq: Int64) throws -> SessionSummary {
        let json = #"{"t":"welcome","host":{"name":"mac"},"clock":1,"sessions":[{"id":"\#(sid)","agent":"claude","cwd":"/w","surface":"terminal","rc":true,"status":"\#(status)","turn":"\#(turn)","last_seq":\#(lastSeq)}]}"#
        guard case .welcome(let w) = try ServerMessage(json: Data(json.utf8)), let s = w.sessions.first else {
            throw RCAError.malformed("welcome")
        }
        return s
    }

    func event(_ seq: Int64, at: Int64, _ fields: String) throws -> Event {
        let json = #"{"t":"event","s":"\#(sid)","seq":\#(seq),"at":\#(at),"# + fields + "}"
        guard case .event(let e) = try ServerMessage(json: Data(json.utf8)) else { throw RCAError.malformed("event") }
        return e
    }

    func updated(_ seq: Int64, at: Int64, turn: String = "idle") throws -> Event {
        try event(seq, at: at, #""kind":"session.updated","id":"\#(sid)","agent":"claude","cwd":"/w","surface":"terminal","rc":true,"status":"active","turn":"\#(turn)""#)
    }

    var request: String { #""kind":"approval.requested","n":3,"tool":"Bash","summary":"ls","input":{},"options":["allow","deny"]"# }

    @Test func historyDoesNotChangeTheWelcomedState() throws {
        let model = SessionModel(summary: try summary(lastSeq: 10))
        try model.apply(event(4, at: 100, #""kind":"turn.updated","state":"running","gen":1"#), live: false)
        try model.apply(updated(5, at: 100, turn: "running"), live: false)
        #expect(model.summary.turn == .idle, "replayed history")
        #expect(model.lastSeq == 5)
        #expect(model.items.isEmpty)
        // After caught_up, whatever the event's time.
        try model.apply(event(11, at: 50, #""kind":"turn.updated","state":"running","gen":2"#), live: true)
        #expect(model.summary.turn == .running, "live")
    }

    @Test func historyFillsTheTimeline() throws {
        let model = SessionModel(summary: try summary(lastSeq: 10))
        try model.apply(event(4, at: 100, #""kind":"message.user","origin":"pc","text":"hi""#), live: false)
        try model.apply(event(4, at: 100, #""kind":"message.user","origin":"pc","text":"hi""#), live: true)
        #expect(model.items.count == 1, "applied once")
    }

    @Test func historyApprovalsShowOnlyWhileOneIsOpen() throws {
        let open = SessionModel(summary: try summary(turn: "awaiting_approval", lastSeq: 10))
        try open.apply(event(9, at: 100, request), live: false)
        #expect(open.approval?.n == 3)
        let answered = SessionModel(summary: try summary(lastSeq: 10))
        try answered.apply(event(9, at: 100, request), live: false)
        #expect(answered.approval == nil)
        try answered.apply(event(11, at: 100, request), live: true)
        #expect(answered.approval?.n == 3, "live")
    }

    @Test func aWelcomeWithNoApprovalOpenDropsTheOldOne() throws {
        let model = SessionModel(summary: try summary(lastSeq: 10))
        try model.apply(event(11, at: 100, request), live: true)
        #expect(model.approval?.n == 3)
        // Answered at the Mac while this device was away.
        model.welcomed(try summary(lastSeq: 30))
        #expect(model.approval == nil)
        // Still open: kept.
        try model.apply(event(31, at: 100, request), live: true)
        model.welcomed(try summary(turn: "awaiting_approval", lastSeq: 31))
        #expect(model.approval?.n == 3)
    }

    @Test func aKeptApprovalCantBeAnsweredUntilCaughtUp() throws {
        let model = SessionModel(summary: try summary(lastSeq: 10))
        try model.apply(event(11, at: 100, request), live: true)
        #expect(model.approvalActionable)
        // An approval is open, but maybe another one: answered and replaced while away.
        model.welcomed(try summary(turn: "awaiting_approval", lastSeq: 30))
        #expect(model.approval?.n == 3 && !model.approvalActionable)
        model.caughtUp()
        #expect(model.approvalActionable)
    }

    @Test func onlyTheCurrentApprovalCanBeAnswered() throws {
        let model = SessionModel(summary: try summary(lastSeq: 10))
        try model.apply(event(11, at: 100, request), live: true)
        let tapped = try #require(model.approval)
        #expect(model.canAnswer(tapped))
        // Reconnected while the user authenticated: not until caught up.
        model.welcomed(try summary(turn: "awaiting_approval", lastSeq: 30))
        #expect(!model.canAnswer(tapped))
        model.caughtUp()
        #expect(model.canAnswer(tapped))
        // Replaced by another request.
        try model.apply(event(31, at: 100, #""kind":"approval.requested","n":31,"tool":"Bash","summary":"rm","input":{},"options":["allow","deny"]"#), live: true)
        #expect(!model.canAnswer(tapped))
    }

    @Test func aClosedSessionReopensOnlyWithALiveUpdate() throws {
        let model = SessionModel(summary: try summary(lastSeq: 10))
        model.markClosed()
        #expect(model.summary.status == .closed)
        // From the replay: history, so it changes nothing.
        try model.apply(updated(11, at: 1000), live: false)
        #expect(model.summary.status == .closed && !model.summary.rc)
        // A later event without a summary can't bring the controls back.
        try model.apply(event(12, at: 1001, #""kind":"message.user","origin":"pc","text":"hi""#), live: true)
        #expect(model.summary.status == .closed && !model.summary.rc)
        // A live update does, and later events keep it open.
        try model.apply(updated(13, at: 1002, turn: "running"), live: true)
        #expect(model.summary.status != .closed && model.summary.rc && model.summary.turn == .running)
        try model.apply(event(14, at: 1003, #""kind":"message.user","origin":"pc","text":"hi""#), live: true)
        #expect(model.summary.status != .closed)
    }

    @Test func aWelcomeListingTheSessionReopensIt() throws {
        let model = SessionModel(summary: try summary(lastSeq: 10))
        model.markClosed()
        model.welcomed(try summary(turn: "running", lastSeq: 20))
        #expect(model.summary.status != .closed && model.summary.turn == .running)
        try model.apply(event(21, at: 900, #""kind":"message.user","origin":"pc","text":"hi""#), live: false)
        #expect(model.summary.status != .closed, "no longer gone")
    }
}
