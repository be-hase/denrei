import DenreiKit
import Foundation
import Testing
@testable import Denrei

@MainActor
struct SessionModelTests {
    let sid = "claude:a"

    func summary(turn: String = "idle", status: String = "active", lastSeq: Int64) throws -> SessionSummary {
        let json = #"{"t":"welcome","host":{"name":"mac"},"clock":1,"sessions":[{"id":"\#(sid)","agent":"claude","cwd":"/w","surface":"terminal","rc":true,"status":"\#(status)","turn":"\#(turn)","last_seq":\#(lastSeq)}]}"#
        guard case .welcome(let w) = try ServerMessage(json: Data(json.utf8)), let s = w.sessions.first else {
            throw DenreiError.malformed("welcome")
        }
        return s
    }

    func event(_ seq: Int64, at: Int64, _ fields: String) throws -> Event {
        let json = #"{"t":"event","s":"\#(sid)","seq":\#(seq),"at":\#(at),"# + fields + "}"
        guard case .event(let e) = try ServerMessage(json: Data(json.utf8)) else { throw DenreiError.malformed("event") }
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

    @Test func anInstructionSentAgainKeepsItsCommandUntilAnswered() throws {
        let model = SessionModel(summary: try summary(lastSeq: 0))
        let first = model.promptAttempt(text: "run it", attachments: [], now: Date(timeIntervalSince1970: 1))
        // Its answer lost: the same instruction is the same command, at the same time.
        let again = model.promptAttempt(text: "run it", attachments: [], now: Date(timeIntervalSince1970: 9))
        #expect(again == first)
        // Changed (text or images): a new one.
        let changed = model.promptAttempt(text: "run it", attachments: ["a1"])
        #expect(changed.commandID != first.commandID)
        #expect(model.promptAttempt(text: "run it", attachments: ["a1"]) == changed)
        // Answered: a new one from then on.
        model.promptSettled(changed)
        #expect(model.unansweredPrompt == nil)
        #expect(model.promptAttempt(text: "run it", attachments: ["a1"]).commandID != changed.commandID)
        // Settling an older attempt leaves the current one.
        let current = try #require(model.unansweredPrompt)
        model.promptSettled(first)
        #expect(model.unansweredPrompt == current)
    }

    @Test func anInstructionDroppedForAGoneImageComesBackToTheComposer() throws {
        let model = SessionModel(summary: try summary(lastSeq: 0))
        let sent = model.promptAttempt(text: "what is in this photo?", attachments: ["a1"])
        model.promptHanded(sent)
        model.promptSettled(sent)
        model.draft = "and then"
        let other = #""kind":"prompt.state","command_id":"someone-else","state":"rejected","reason":"attachment_gone""#
        try model.apply(event(1, at: 1, other), live: true)
        #expect(model.draft == "and then", "only this device's own instruction")
        let mine = #""kind":"prompt.state","command_id":"\#(sent.commandID)","state":"rejected","reason":"attachment_gone""#
        try model.apply(event(2, at: 2, mine), live: true)
        #expect(model.draft == "and then what is in this photo?")
        guard case let .notice(text, level)? = model.items.last?.kind else { Issue.record("a notice"); return }
        #expect(level == .warn && text.contains("nothing reached the agent"))
        // Once.
        try model.apply(event(3, at: 3, mine), live: true)
        #expect(model.draft == "and then what is in this photo?")
        #expect(model.dropped(sent.commandID))
        // Said before the result: the words are still in the composer, and stay once.
        let early = model.promptAttempt(text: "and this one", attachments: ["a2"])
        model.promptHanded(early)
        model.draft = "and this one"
        let gone = #""kind":"prompt.state","command_id":"\#(early.commandID)","state":"rejected","reason":"attachment_gone""#
        try model.apply(event(4, at: 4, gone), live: true)
        #expect(model.draft == "and this one" && model.dropped(early.commandID))
    }

    /// The Mac's English is shown in the app's language (here, English) when it is known: a
    /// notice by its code, a reason as it is written.
    @Test func theMacsWordsAreShownAsTheAppWordsThem() throws {
        let model = SessionModel(summary: try summary(lastSeq: 0))
        func last() -> String? {
            guard case let .notice(text, _)? = model.items.last?.kind else { return nil }
            return text
        }
        try model.apply(event(1, at: 1, #""kind":"notice","level":"warn","code":"approval.at_pc","text":"Approval needed at the PC (too large to show on a device): Bash: ls""#), live: true)
        #expect(last() == "Approval needed at the Mac (too large to show on a device): Bash: ls")
        try model.apply(event(2, at: 2, #""kind":"notice","level":"info","code":"agent.notification","text":"Claude needs your permission""#), live: true)
        #expect(last() == "Claude needs your permission")
        try model.apply(event(3, at: 3, #""kind":"prompt.state","command_id":"c","state":"discarded","reason":"rc was turned off (turned off at the PC)""#), live: true)
        #expect(last() == "Discarded: rc was turned off (turned off at the Mac)")
        try model.apply(event(4, at: 4, #""kind":"prompt.state","command_id":"c2","state":"discarded","reason":"a reason this app doesn't know""#), live: true)
        #expect(last() == "Discarded: a reason this app doesn't know")
    }

    @Test func aSessionNamesTheImagesItShows() throws {
        let model = SessionModel(summary: try summary(lastSeq: 0))
        try model.apply(event(1, at: 1, #""kind":"message.user","origin":"device","text":"","attachments":[{"id":"a1","mime":"image/png","bytes":3,"width":2,"height":1}]"#), live: true)
        try model.apply(event(2, at: 2, #""kind":"tool.started","tool_use_id":"t1","name":"Read","summary":"x.png","input":{}"#), live: true)
        try model.apply(event(3, at: 3, #""kind":"tool.finished","tool_use_id":"t1","ok":true,"image":{"id":"a2","mime":"image/jpeg","bytes":9,"width":4,"height":4}"#), live: true)
        #expect(model.imageIDs == ["a1", "a2"])
    }
}
