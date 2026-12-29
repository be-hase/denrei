import DenreiKit
import Foundation
import Testing
@testable import Denrei

@MainActor
struct SessionModelTests {
    @Test func lineBreaksAroundAPromptDontShow() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        model.apply(event(1, at: 1, #""kind":"message.user","origin":"pc","text":"one\n\n  two\n""#), live: true)
        guard case .user(let text, _, _)? = model.items.last?.kind else { Issue.record("message.user"); return }
        #expect(text == "one\n\n  two")
    }

    let sid = "claude:a"

    func summary(turn: String = "idle", status: String = "active", lastSeq: Int64, agent: String = "claude", queue: Int = 0) -> String {
        #"{"id":"\#(sid)","agent":"\#(agent)","cwd":"/w","surface":"terminal","rc":true,"status":"\#(status)","turn":"\#(turn)","last_seq":\#(lastSeq),"queue":\#(queue)}"#
    }

    func event(_ seq: Int64, at: Int64, _ fields: String) -> String {
        #"{"t":"event","s":"\#(sid)","seq":\#(seq),"at":\#(at),"# + fields + "}"
    }

    func updated(_ seq: Int64, at: Int64, turn: String = "idle") -> String {
        event(seq, at: at, #""kind":"session.updated","id":"\#(sid)","agent":"claude","cwd":"/w","surface":"terminal","rc":true,"status":"active","turn":"\#(turn)""#)
    }

    var request: String { #""kind":"approval.requested","n":3,"tool":"Bash","summary":"ls","input":{},"options":["allow","deny"]"# }

    @Test func historyDoesNotChangeTheWelcomedState() throws {
        let model = try SessionModel.told(summary(lastSeq: 10))
        model.apply(event(4, at: 100, #""kind":"turn.updated","state":"running","gen":1"#), live: false)
        model.apply(updated(5, at: 100, turn: "running"), live: false)
        #expect(model.summary.turn == .idle, "replayed history")
        #expect(model.lastSeq == 5)
        #expect(model.items.isEmpty)
        // After caught_up, whatever the event's time.
        model.apply(event(11, at: 50, #""kind":"turn.updated","state":"running","gen":2"#), live: true)
        #expect(model.summary.turn == .running, "live")
    }

    @Test func historyFillsTheTimeline() throws {
        let model = try SessionModel.told(summary(lastSeq: 10))
        model.apply(event(4, at: 100, #""kind":"message.user","origin":"pc","text":"hi""#), live: false)
        model.apply(event(4, at: 100, #""kind":"message.user","origin":"pc","text":"hi""#), live: true)
        #expect(model.items.count == 1, "applied once")
    }

    @Test func historyApprovalsShowOnlyWhileOneIsOpen() throws {
        let open = try SessionModel.told(summary(turn: "awaiting_approval", lastSeq: 10))
        open.apply(event(9, at: 100, request), live: false)
        #expect(open.approval?.n == 3)
        let answered = try SessionModel.told(summary(lastSeq: 10))
        answered.apply(event(9, at: 100, request), live: false)
        #expect(answered.approval == nil)
        answered.apply(event(11, at: 100, request), live: true)
        #expect(answered.approval?.n == 3, "live")
    }

    @Test func aWelcomeWithNoApprovalOpenDropsTheOldOne() throws {
        let model = try SessionModel.told(summary(lastSeq: 10))
        model.apply(event(11, at: 100, request), live: true)
        #expect(model.approval?.n == 3)
        // Answered at the Mac while this device was away.
        model.welcomed(summary(lastSeq: 30))
        #expect(model.approval == nil)
        // Still open: kept.
        model.apply(event(31, at: 100, request), live: true)
        model.welcomed(summary(turn: "awaiting_approval", lastSeq: 31))
        #expect(model.approval?.n == 3)
    }

    @Test func aKeptApprovalCantBeAnsweredUntilCaughtUp() throws {
        let model = try SessionModel.told(summary(lastSeq: 10))
        model.apply(event(11, at: 100, request), live: true)
        #expect(model.approvalActionable)
        // An approval is open, but maybe another one: answered and replaced while away.
        model.welcomed(summary(turn: "awaiting_approval", lastSeq: 30))
        #expect(model.approval?.n == 3 && !model.approvalActionable)
        model.caughtUp()
        #expect(model.approvalActionable)
    }

    @Test func onlyTheCurrentApprovalCanBeAnswered() throws {
        let model = try SessionModel.told(summary(lastSeq: 10))
        model.apply(event(11, at: 100, request), live: true)
        let tapped = try #require(model.approval)
        #expect(model.canAnswer(tapped))
        // Reconnected while the user authenticated: not until caught up.
        model.welcomed(summary(turn: "awaiting_approval", lastSeq: 30))
        #expect(!model.canAnswer(tapped))
        model.caughtUp()
        #expect(model.canAnswer(tapped))
        // Replaced by another request.
        model.apply(event(31, at: 100, #""kind":"approval.requested","n":31,"tool":"Bash","summary":"rm","input":{},"options":["allow","deny"]"#), live: true)
        #expect(!model.canAnswer(tapped))
    }

    @Test func aClosedSessionReopensOnlyWithALiveUpdate() throws {
        let model = try SessionModel.told(summary(lastSeq: 10))
        model.markClosed()
        #expect(model.summary.status == .closed)
        // From the replay: history, so it changes nothing.
        model.apply(updated(11, at: 1000), live: false)
        #expect(model.summary.status == .closed && !model.summary.rc)
        // A later event without a summary can't bring the controls back.
        model.apply(event(12, at: 1001, #""kind":"message.user","origin":"pc","text":"hi""#), live: true)
        #expect(model.summary.status == .closed && !model.summary.rc)
        // A live update does, and later events keep it open.
        model.apply(updated(13, at: 1002, turn: "running"), live: true)
        #expect(model.summary.status != .closed && model.summary.rc && model.summary.turn == .running)
        model.apply(event(14, at: 1003, #""kind":"message.user","origin":"pc","text":"hi""#), live: true)
        #expect(model.summary.status != .closed)
    }

    @Test func aWelcomeListingTheSessionReopensIt() throws {
        let model = try SessionModel.told(summary(lastSeq: 10))
        model.markClosed()
        model.welcomed(summary(turn: "running", lastSeq: 20))
        #expect(model.summary.status != .closed && model.summary.turn == .running)
        model.apply(event(21, at: 900, #""kind":"message.user","origin":"pc","text":"hi""#), live: false)
        #expect(model.summary.status != .closed, "no longer gone")
    }

    @Test func anInstructionSentAgainKeepsItsCommandUntilAnswered() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        let first = try #require(model.promptAttempt(text: "run it", attachments: []))
        // Its answer lost: the same instruction is the same command, at the same time.
        let again = try #require(model.promptAttempt(text: "run it", attachments: []))
        #expect(again == first)
        // Changed (text or images): a new one.
        let changed = try #require(model.promptAttempt(text: "run it", attachments: ["a1"]))
        #expect(changed.commandID != first.commandID)
        #expect(model.promptAttempt(text: "run it", attachments: ["a1"]) == changed)
        // Answered: a new one from then on.
        model.promptSettled(changed)
        #expect(model.unansweredPrompts == [first])
        #expect(model.promptAttempt(text: "run it", attachments: ["a1"])?.commandID != changed.commandID)
        // Settling an older attempt leaves the current one.
        let current = try #require(model.unansweredPrompts.last)
        model.promptSettled(first)
        #expect(model.unansweredPrompts == [current])
    }

    @Test func anInstructionTheMacIsSeenToHaveIsAnotherOneWhenWrittenAgain() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        let lost = try #require(model.promptAttempt(text: "go on", attachments: []))
        model.promptHanded(lost)
        model.promptUnanswered(lost)
        #expect(model.promptAttempt(text: "go on", attachments: []) == lost, "it may not have arrived")
        model.apply(event(1, at: 1, #""kind":"prompt.state","command_id":"\#(lost.commandID)","state":"delivered""#), live: false)
        #expect(model.promptAttempt(text: "go on", attachments: [])?.commandID != lost.commandID)
    }

    @Test func theWordsOfALostAnswerLeaveTheComposerOnceTheMacIsSeenToHaveThem() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        var seq: Int64 = 0
        func lose(_ text: String) throws -> PromptAttempt {
            model.draft = text
            let attempt = try #require(model.promptAttempt(text: text, attachments: []))
            model.promptHanded(attempt)
            #expect(model.promptUnanswered(attempt, draft: text))
            return attempt
        }
        func say(_ attempt: PromptAttempt, _ state: String) throws {
            seq += 1
            model.apply(event(seq, at: seq, #""kind":"prompt.state","command_id":"\#(attempt.commandID)",\#(state)"#), live: true)
        }
        // Queued is enough: the Mac has it.
        var lost = try lose("go on")
        #expect(model.draft == "go on")
        try say(lost, #""state":"queued","position":1"#)
        #expect(model.draft == "" && model.unansweredPrompts.isEmpty)
        // Something was written since: it stays.
        lost = try lose("go on")
        model.draft = "go on, but slowly"
        try say(lost, #""state":"delivered""#)
        #expect(model.draft == "go on, but slowly")
        // So do the same words, about an image added since.
        lost = try lose("go on")
        let chip = model.images.reserve()
        try say(lost, #""state":"delivered""#)
        #expect(model.draft == "go on")
        model.images.remove(chip)
        // Discarded: its row has the words.
        lost = try lose("go on")
        try say(lost, #""state":"discarded","reason":"stopped""#)
        #expect(model.draft == "" && model.items.last?.id == "failed-\(lost.commandID)")
        // Put back into the composer: there once.
        lost = try lose("look")
        try say(lost, #""state":"rejected","reason":"gone","detail":{"code":"attachment_gone"}"#)
        #expect(model.draft == "look" && model.dropped(lost.commandID))
        #expect(model.promptAttempt(text: "look", attachments: [])?.commandID != lost.commandID)
        // Said while the answer was still waited for: nothing is left to find out.
        let early = try #require(model.promptAttempt(text: "and this", attachments: []))
        model.promptHanded(early)
        try say(early, #""state":"delivered""#)
        #expect(!model.promptUnanswered(early, draft: "and this"))
        #expect(!model.pending.contains { $0.commandID == early.commandID })
    }

    @Test func anInstructionCancelledInTheQueueComesBackToTheComposer() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        var seq: Int64 = 0
        func say(_ id: String, _ state: String) throws {
            seq += 1
            model.apply(event(seq, at: seq, #""kind":"prompt.state","command_id":"\#(id)",\#(state)"#), live: true)
        }
        func queued(_ text: String) throws -> String {
            let attempt = try #require(model.promptAttempt(text: text, attachments: []))
            model.promptHanded(attempt)
            model.promptSettled(attempt)
            try say(attempt.commandID, #""state":"queued","position":1"#)
            #expect(model.pending.last?.isQueued == true)
            return attempt.commandID
        }
        let cancelled = #""state":"discarded","reason":"cancelled","detail":{"code":"cancelled"}"#
        // From here: its words are there again, and no row or notice is left.
        var id = try queued("go on")
        model.cancelBegan(id)
        #expect(model.cancelling == [id])
        try say(id, cancelled)
        model.cancelAnswered(id)
        #expect(model.cancelling.isEmpty && model.pending.isEmpty && model.items.isEmpty)
        #expect(model.draft == "go on")
        // Something is written there: it comes back above that.
        model.draft = "something else"
        id = try queued("and this")
        model.cancelBegan(id)
        try say(id, cancelled)
        #expect(model.draft == "and this\nsomething else" && model.pending.isEmpty && model.items.isEmpty)
        // From another device: it goes.
        model.draft = ""
        try say(queued("that too"), cancelled)
        #expect(model.draft == "" && model.pending.isEmpty && model.items.isEmpty)
        // Sent before the app was started again.
        try say("c9", #""state":"queued","position":1,"text":"look""#)
        model.cancelBegan("c9")
        try say("c9", cancelled)
        #expect(model.draft == "look")
        // Before the answer to its sending: the composer still has it, and keeps it.
        model.draft = "right away"
        let early = try #require(model.promptAttempt(text: "right away", attachments: []))
        model.promptHanded(early)
        try say(early.commandID, #""state":"queued","position":1"#)
        model.cancelBegan(early.commandID)
        try say(early.commandID, cancelled)
        #expect(model.draft == "right away" && model.dropped(early.commandID))
        // A slash command is sent with less space than was written.
        model.draft = "/review  42"
        let slash = try #require(model.promptAttempt(text: "/review 42", attachments: []))
        model.promptHanded(slash, draft: "/review  42")
        try say(slash.commandID, #""state":"queued","position":1"#)
        model.cancelBegan(slash.commandID)
        try say(slash.commandID, cancelled)
        #expect(model.draft == "/review  42" && model.dropped(slash.commandID))
        // The Mac has it masked, and this device as it was written.
        model.draft = ""
        try say("c10", #""state":"queued","position":1,"text":"the key is …","partial":true"#)
        model.does(CoreCall("handed_over", ["id": "c10", "text": "the key is k1", "attachments": [String](), "draft": "the key is k1"]))
        model.cancelBegan("c10")
        try say("c10", cancelled)
        #expect(model.draft == "the key is k1")
        // The first of a full queue, after more were refused.
        model.draft = ""
        let first = try #require(model.promptAttempt(text: "first of many", attachments: []))
        for n in 0..<120 {
            let attempt = n == 0 ? first : try #require(model.promptAttempt(text: "one of many \(n)", attachments: []))
            model.promptHanded(attempt)
            model.promptSettled(attempt)
            if n < 50 {
                try say(attempt.commandID, #""state":"queued","position":\#(n + 1),"text":"…","partial":true"#)
            } else {
                model.promptRefused(attempt)
            }
        }
        model.cancelBegan(first.commandID)
        try say(first.commandID, cancelled)
        #expect(model.draft == "first of many")
        // Discarded for another reason since: its row says why.
        model.draft = ""
        id = try queued("last")
        model.cancelBegan(id)
        try say(id, #""state":"discarded","reason":"stopped""#)
        #expect(model.draft == "" && model.items.last?.id == "failed-\(id)")
    }

    @Test func anInstructionDiscardedAfterItsAnswerWasLostCanBeSentAgain() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        let lost = try #require(model.promptAttempt(text: "go on", attachments: []))
        model.promptHanded(lost)
        model.promptUnanswered(lost)
        model.apply(event(1, at: 1, #""kind":"prompt.state","command_id":"\#(lost.commandID)","state":"discarded","reason":"stopped""#), live: true)
        let row = try #require(model.items.last)
        model.requestResend(row)
        model.resending(try #require(model.resendRequest))
        let again = try #require(model.promptAttempt(text: "go on", attachments: []))
        #expect(again.commandID != lost.commandID, "the Mac doesn't run the same command twice")
        model.promptHanded(again)
        #expect(model.pending.map(\.commandID) == [again.commandID])
    }

    @Test func anInstructionDroppedForAGoneImageComesBackToTheComposer() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        let sent = try #require(model.promptAttempt(text: "what is in this photo?", attachments: ["a1"]))
        model.promptHanded(sent)
        model.promptSettled(sent)
        model.draft = "and then"
        let other = #""kind":"prompt.state","command_id":"someone-else","state":"rejected","reason":"an image of it is no longer kept","detail":{"code":"attachment_gone"}"#
        model.apply(event(1, at: 1, other), live: true)
        #expect(model.draft == "and then", "only this device's own instruction")
        let mine = #""kind":"prompt.state","command_id":"\#(sent.commandID)","state":"rejected","reason":"an image of it is no longer kept","detail":{"code":"attachment_gone"}"#
        model.apply(event(2, at: 2, mine), live: true)
        #expect(model.draft == "and then what is in this photo?")
        guard case let .notice(text, level)? = model.items.last?.kind else { Issue.record("a notice"); return }
        #expect(level == .warn && text.text.contains("nothing reached the agent"))
        // Once.
        model.apply(event(3, at: 3, mine), live: true)
        #expect(model.draft == "and then what is in this photo?")
        #expect(model.dropped(sent.commandID))
        // Said before the result: the words are still in the composer, and stay once.
        let early = try #require(model.promptAttempt(text: "and this one", attachments: ["a2"]))
        model.promptHanded(early)
        model.draft = "and this one"
        let gone = #""kind":"prompt.state","command_id":"\#(early.commandID)","state":"rejected","reason":"an image of it is no longer kept","detail":{"code":"attachment_gone"}"#
        model.apply(event(4, at: 4, gone), live: true)
        #expect(model.draft == "and this one" && model.dropped(early.commandID))
    }

    /// Reads the rows as SwiftUI may, and says something each time.
    private final class Reader: Sendable {
        let model: SessionModel
        var asked = 0
        init(_ model: SessionModel) { self.model = model }

        func watch() {
            withObservationTracking {
                #expect(model.entries.count == model.items.count)
            } onChange: {
                MainActor.assumeIsolated {
                    #expect(self.model.entries.count == self.model.items.count)
                    self.asked += 1
                    self.watch()
                    if self.asked < 20 { self.model.localNotice("Notice \(self.asked)") }
                }
            }
        }
    }

    /// SwiftUI may draw what waits to be drawn right as a model begins to change, and the views may
    /// tell the model something then.
    @Test func theRowsAreInStepWhenTheyAreReadAsTheyChange() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        let reader = Reader(model)
        reader.watch()
        for seq in 1...10 {
            model.apply(event(Int64(seq), at: 1, #""kind":"message.assistant","final":true,"markdown":"Line \#(seq).""#), live: true)
            #expect(model.entries.count == model.items.count && model.items.contains { $0.id == String(seq) })
        }
        // One whose rows are fewer.
        model.reset(summary(lastSeq: 20))
        #expect(model.entries.count == model.items.count && reader.asked >= 10)
    }

    /// The Mac's English is shown in the app's language (here, English) when its code is known;
    /// the agent's words, and a reason without a code, as they came.
    @Test func theMacsWordsAreShownAsTheAppWordsThem() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        func last() -> String? {
            guard case let .notice(text, _)? = model.items.last?.kind else { return nil }
            return text.text
        }
        model.apply(event(1, at: 1, #""kind":"notice","level":"warn","code":"approval.at_pc","text":"Approval needed at the PC (too large to show on a device): Bash: ls","detail":{"code":"approval_at_pc","why":"too_large","summary":"Bash: ls"}"#), live: true)
        #expect(last() == "Approval needed at the Mac (too large to show on a device): Bash: ls")
        model.apply(event(2, at: 2, #""kind":"notice","level":"info","code":"agent.notification","text":"Claude needs your permission""#), live: true)
        #expect(last() == "Claude needs your permission")
        model.apply(event(3, at: 3, #""kind":"prompt.state","command_id":"c","state":"discarded","reason":"rc was turned off (turned off at the PC)","detail":{"code":"rc_turned_off","reason":{"code":"turned_off_at_pc"}}"#), live: true)
        #expect(last() == "Discarded: the session ended")
        model.apply(event(4, at: 4, #""kind":"prompt.state","command_id":"c2","state":"discarded","reason":"a reason this app doesn't know""#), live: true)
        #expect(last() == "Discarded: a reason this app doesn't know")
    }

    @Test func aSessionNamesTheImagesItShows() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        model.apply(event(1, at: 1, #""kind":"message.user","origin":"device","text":"","attachments":[{"id":"a1","mime":"image/png","bytes":3,"width":2,"height":1}]"#), live: true)
        model.apply(event(2, at: 2, #""kind":"tool.started","tool_use_id":"t1","name":"Read","summary":"x.png","input":{}"#), live: true)
        model.apply(event(3, at: 3, #""kind":"tool.finished","tool_use_id":"t1","ok":true,"image":{"id":"a2","mime":"image/jpeg","bytes":9,"width":4,"height":4}"#), live: true)
        #expect(model.imageIDs == ["a1", "a2"])
    }

    // MARK: The row at the end of a running turn, and how far instructions got

    func notices(_ model: SessionModel) -> [String] {
        model.items.compactMap { if case let .notice(text, _) = $0.kind { text.text } else { nil } }
    }

    @Test func theRowFollowsTheTurn() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        #expect(model.activity == nil)
        // Thinking, from the turn's start as the Mac timed it.
        model.apply(event(1, at: 1_765_700_000_000, #""kind":"turn.updated","state":"running","gen":3,"origin":"device""#), live: true)
        #expect(model.activity == .thinking)
        #expect(model.activitySince == Date(timeIntervalSince1970: 1_765_700_000))
        // A tool runs: its name and what it is about, as its row says.
        model.apply(event(2, at: 1_765_700_001_000, #""kind":"tool.started","tool_use_id":"t1","name":"Bash","summary":"Bash: npm test","input":{"command":"npm test"}"#), live: true)
        #expect(model.activity == .tool(name: "Bash", about: "npm test", whole: "npm test"))
        #expect(model.activity?.text == "Running Bash: npm test")
        // An approval is open.
        model.apply(event(3, at: 1_765_700_002_000, #""kind":"turn.updated","state":"awaiting_approval","gen":3,"origin":"device""#), live: true)
        #expect(model.activity == .approval)
        #expect(model.activity?.text == "Waiting for your approval")
        #expect(model.activitySince == Date(timeIntervalSince1970: 1_765_700_000), "the same turn")
        model.apply(event(4, at: 1_765_700_003_000, #""kind":"turn.updated","state":"running","gen":3,"origin":"device""#), live: true)
        model.apply(event(5, at: 1_765_700_004_000, #""kind":"tool.finished","tool_use_id":"t1","ok":true"#), live: true)
        #expect(model.activity == .thinking)
        model.apply(event(6, at: 1_765_700_005_000, #""kind":"turn.updated","state":"stopping","gen":3,"origin":"device""#), live: true)
        #expect(model.activity == .stopping)
        // The turn ends: no row.
        model.apply(event(7, at: 1_765_700_006_000, #""kind":"turn.updated","state":"idle","gen":3,"origin":"device""#), live: true)
        #expect(model.activity == nil && model.activitySince == nil)
        // Nor for a session no longer rc on.
        model.apply(event(8, at: 1_765_700_007_000, #""kind":"turn.updated","state":"running","gen":4,"origin":"pc""#), live: true)
        #expect(model.activity == .thinking)
        model.markClosed()
        #expect(model.activity == nil)
    }

    @Test func aTurnWithNoStartInViewIsTimedFromWhenItWasSeen() throws {
        let before = Date.now
        let model = try SessionModel.told(summary(turn: "running", lastSeq: 40))
        model.welcomed(summary(turn: "running", lastSeq: 40))
        #expect(model.activity == .thinking)
        let since = try #require(model.activitySince)
        #expect(since >= before && since <= .now)
        // Its start in the history replaces it.
        model.apply(event(39, at: 1_765_700_000_000, #""kind":"turn.updated","state":"running","gen":9,"origin":"pc""#), live: false)
        #expect(model.activitySince == Date(timeIntervalSince1970: 1_765_700_000))
    }

    @Test func elapsedTime() {
        #expect(TurnActivity.elapsed(0) == "0 s")
        #expect(TurnActivity.elapsed(12) == "12 s")
        #expect(TurnActivity.elapsed(-3) == "0 s", "the Mac's clock ahead of this one")
        #expect(TurnActivity.elapsed(65) == "1 min 5 s")
        #expect(TurnActivity.elapsed(3599) == "59 min 59 s")
        #expect(TurnActivity.elapsed(3600 + 5 * 60 + 9) == "1 h 5 min")
        // VoiceOver: to the minute, nothing in the first one.
        #expect(TurnActivity.spokenElapsed(59).isEmpty)
        #expect(TurnActivity.spokenElapsed(61) == TurnActivity.spokenElapsed(119))
        #expect(!TurnActivity.spokenElapsed(61).isEmpty)
    }

    @Test func stillDotsWithReduceMotion() {
        let now = Date(timeIntervalSinceReferenceDate: 1000)
        #expect(ThinkingDots.lit(at: now, animated: false) == nil)
        #expect(ThinkingDots.lit(at: now.addingTimeInterval(0.4), animated: false) == nil)
        let lit = (0..<3).compactMap { ThinkingDots.lit(at: now.addingTimeInterval(0.2 + Double($0) * 0.4), animated: true) }
        #expect(Set(lit) == [0, 1, 2], "one after another")
    }

    @Test func anInstructionShowsHowFarItGot() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        let sent = try #require(model.promptAttempt(text: "run the tests", attachments: []))
        model.promptHanded(sent)
        #expect(model.pending.map(\.delivery) == [.sending])
        // Queued: its row says so, no notice.
        let queued = #""kind":"prompt.state","command_id":"\#(sent.commandID)","state":"queued","position":2"#
        model.apply(event(1, at: 1, queued), live: true)
        #expect(model.pending.map(\.delivery) == [.queued(position: 2)])
        #expect(notices(model).isEmpty)
        // Delivered, then its message: the row is the message's now.
        model.apply(event(2, at: 2, #""kind":"prompt.state","command_id":"\#(sent.commandID)","state":"delivered""#), live: true)
        #expect(model.pending.isEmpty, "handed to the agent")
        model.apply(event(3, at: 3, #""kind":"message.user","origin":"device","command_id":"\#(sent.commandID)","text":"run the tests""#), live: true)
        #expect(model.pending.isEmpty)
        let row = try #require(model.items.last)
        #expect(model.delivery(of: row) == .delivered)
        #expect(notices(model).isEmpty)
        // No sign the agent got it after all.
        model.apply(event(4, at: 4, #""kind":"prompt.state","command_id":"\#(sent.commandID)","state":"unknown","reason":"this instruction may not have arrived; resend it if needed""#), live: true)
        #expect(model.delivery(of: row) == .unconfirmed)
        #expect(notices(model).isEmpty)
        #expect(Delivery.unconfirmed.text == "May not have arrived")
    }

    /// The app was started again since it was sent (or another device sent it).
    @Test func anInstructionThatWaitsShowsWhatItSaysAndCanBeSentAgain() throws {
        let model = try SessionModel.told(summary(lastSeq: 0, queue: 2))
        model.apply(event(1, at: 1, #""kind":"prompt.state","command_id":"c1","state":"queued","position":1,"text":"run the tests""#), live: false)
        model.apply(event(2, at: 2, #""kind":"prompt.state","command_id":"c2","state":"queued","position":2,"text":"look at this","images":2"#), live: false)
        #expect(model.pending.map(\.text) == ["run the tests", "look at this"])
        #expect(notices(model).isEmpty)
        model.apply(event(3, at: 3, #""kind":"prompt.state","command_id":"c1","state":"discarded","reason":"stopped""#), live: true)
        #expect(model.pending.map(\.commandID) == ["c2"])
        let row = try #require(model.items.last)
        #expect(row.commandID == "c1" && model.failure(of: "c1")?.images == 0)
        model.requestResend(row)
        #expect(model.resendRequest?.text == "run the tests")
        model.apply(event(4, at: 4, #""kind":"prompt.state","command_id":"c2","state":"discarded","reason":"stopped""#), live: true)
        #expect(model.failure(of: "c2")?.images == 2)
    }

    /// The Mac's answer and its notice say the same, and so does the next change.
    @Test func settingsChangedAFewTimesAreSaidOnce() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        let taken = MacText("Claude Code runs with the new settings.", detail: .object(["code": .string("claude_settings_taken")]))
        for seq in 1...4 {
            model.settingsAnswered(taken)
            model.apply(event(Int64(seq), at: Int64(seq), #""kind":"notice","level":"info","code":"launch.settings_changed","text":"Claude Code runs with the new settings.","detail":{"code":"claude_settings_taken"}"#), live: true)
        }
        #expect(notices(model).count == 1)
        model.settingsAnswered(MacText("unchanged", detail: .object(["code": .string("unchanged")])))
        #expect(notices(model).count == 2)
    }

    @Test func aCallAtTheMacWhoseResultWasNeverReadIsNoFailure() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        model.apply(event(1, at: 1, #""kind":"tool.started","tool_use_id":"t","name":"Bash","summary":"make""#), live: true)
        model.apply(event(2, at: 2, #""kind":"tool.finished","tool_use_id":"t","ok":false,"lost":true"#), live: true)
        guard case .tool(let tool)? = model.items.last?.kind else { Issue.record("no tool row"); return }
        #expect(tool.ok == nil && tool.untold)
    }

    @Test func aClaudeInstructionSentToTheMacsProcessShowsAsSendingUntilDelivered() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        model.apply(event(1, at: 1, #""kind":"prompt.state","command_id":"c1","state":"sent""#), live: true)
        model.apply(event(2, at: 2, #""kind":"message.user","origin":"device","command_id":"c1","text":"go""#), live: true)
        let row = try #require(model.items.last)
        #expect(model.delivery(of: row) == .sending)
        model.apply(event(3, at: 3, #""kind":"prompt.state","command_id":"c1","state":"delivered""#), live: true)
        #expect(model.delivery(of: row) == .delivered)
        #expect(notices(model).isEmpty)
    }

    @Test func aCodexInstructionIsSentThenDelivered() throws {
        let model = try SessionModel.told(summary(lastSeq: 0, agent: "codex"))
        // Another device's: no row on its way here, but its message shows how far it got.
        model.apply(event(1, at: 1, #""kind":"prompt.state","command_id":"c1","state":"sent""#), live: true)
        model.apply(event(2, at: 2, #""kind":"message.user","origin":"device","command_id":"c1","text":"go""#), live: true)
        let row = try #require(model.items.last)
        #expect(model.delivery(of: row) == .sent)
        model.apply(event(3, at: 3, #""kind":"prompt.state","command_id":"c1","state":"delivered""#), live: true)
        #expect(model.delivery(of: row) == .delivered)
        #expect(notices(model).isEmpty)
        // Codex didn't go on with another: not delivered, and why.
        model.apply(event(4, at: 4, #""kind":"prompt.state","command_id":"c2","state":"sent""#), live: true)
        model.apply(event(5, at: 5, #""kind":"message.user","origin":"device","command_id":"c2","text":"and this""#), live: true)
        let other = try #require(model.items.last)
        model.apply(event(6, at: 6, #""kind":"prompt.state","command_id":"c2","state":"discarded","reason":"Codex ended the turn""#), live: true)
        #expect(model.delivery(of: other) == .notDelivered)
        #expect(notices(model) == ["Discarded: Codex ended the turn"])
        // A message from the PC, or from before command ids: no mark.
        model.apply(event(7, at: 7, #""kind":"message.user","origin":"pc","text":"at the Mac""#), live: true)
        #expect(model.delivery(of: try #require(model.items.last)) == nil)
    }

    @Test func anInstructionNotDeliveredLeavesTheEnd() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        // Another device's queued instruction: a notice, as before.
        model.apply(event(1, at: 1, #""kind":"prompt.state","command_id":"other","state":"queued","position":1"#), live: true)
        #expect(notices(model) == ["Queued (position 1)"])
        let mine = try #require(model.promptAttempt(text: "wait", attachments: ["a1"]))
        model.promptHanded(mine)
        #expect(model.pending.first?.images == 1)
        model.apply(event(2, at: 2, #""kind":"prompt.state","command_id":"\#(mine.commandID)","state":"discarded","reason":"stopped from a device""#), live: true)
        #expect(model.pending.isEmpty)
        // Its row stays where it was sent, and says why; no notice repeats it.
        #expect(notices(model) == ["Queued (position 1)"])
        guard case .user("wait", .device, _)? = model.items.last?.kind else { Issue.record("its row"); return }
        #expect(model.delivery(of: model.items.last!) == .notDelivered)
        #expect(model.failure(of: mine.commandID) == FailedPrompt(said: .plain("stopped from a device"), count: 1, images: 1, partial: false))
        // With images, it can't be sent again from its row.
        model.requestResend(model.items.last!)
        #expect(model.resendRequest == nil)
        // Refused by the Mac in its result, or its answer lost: gone, or marked.
        let refused = try #require(model.promptAttempt(text: "again", attachments: []))
        model.promptHanded(refused)
        model.promptRefused(refused)
        #expect(model.pending.isEmpty)
        // Its `prompt.state` adds nothing: the composer says why.
        let count = model.items.count
        model.apply(event(3, at: 3, #""kind":"prompt.state","command_id":"\#(refused.commandID)","state":"rejected","reason":"busy""#), live: true)
        #expect(model.items.count == count)
        let lost = try #require(model.promptAttempt(text: "once more", attachments: []))
        model.promptHanded(lost)
        model.promptUnanswered(lost)
        #expect(model.pending.map(\.delivery) == [.unconfirmed])
        // Sent again, with the same command.
        #expect(model.promptAttempt(text: "once more", attachments: []) == lost)
        model.promptHanded(lost)
        #expect(model.pending.map(\.delivery) == [.sending])
        // A reset history takes them away.
        model.reset(summary(lastSeq: 0))
        #expect(model.pending.isEmpty)
    }

    /// However many are sent in between, answered or not.
    @Test func everyInstructionWithoutAnAnswerKeepsItsCommand() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        let first = try #require(model.promptAttempt(text: "A", attachments: []))
        model.promptHanded(first)
        model.promptUnanswered(first)
        for n in 0..<100 {
            let other = try #require(model.promptAttempt(text: "B\(n)", attachments: []))
            model.promptHanded(other)
            if n % 2 == 0 { model.promptSettled(other) } else { model.promptUnanswered(other) }
        }
        #expect(model.promptAttempt(text: "A", attachments: []) == first)
        // Its answer came: the next one is another.
        model.promptSettled(first)
        #expect(model.promptAttempt(text: "A", attachments: [])?.commandID != first.commandID)
    }

    /// Its words aren't known any more to give back to the composer (the app was started again).
    @Test func anInstructionFromBeforeDroppedForAGoneImageStaysAsARow() throws {
        let model = try SessionModel.told(summary(lastSeq: 0, queue: 1))
        model.apply(event(1, at: 1, #""kind":"prompt.state","command_id":"c1","state":"queued","position":1,"text":"look at this","images":2"#), live: false)
        #expect(model.pending.map(\.text) == ["look at this"])
        model.apply(event(2, at: 2, #""kind":"prompt.state","command_id":"c1","state":"rejected","reason":"an image of it is no longer kept","detail":{"code":"attachment_gone"}"#), live: true)
        #expect(model.draft.isEmpty && model.pending.isEmpty)
        guard case .user("look at this", .device, _)? = model.items.last?.kind else { Issue.record("its row"); return }
        #expect(model.failure(of: "c1")?.images == 2 && model.failure(of: "c1")?.reason != nil)
    }

    @Test func sendAgainCountsTheTimesItWasRefused() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        let first = try #require(model.promptAttempt(text: "deploy", attachments: []))
        model.promptHanded(first)
        model.promptSettled(first)
        model.apply(event(1, at: 1, #""kind":"prompt.state","command_id":"\#(first.commandID)","state":"rejected","reason":"queue full""#), live: true)
        let row = try #require(model.items.last)
        model.requestResend(row)
        let request = try #require(model.resendRequest)
        #expect(request.text == "deploy")
        // The composer takes it: the old row goes, and the new one is on its way.
        model.resending(request)
        #expect(model.resendRequest == nil)
        #expect(!model.items.contains { $0.commandID == first.commandID })
        let second = try #require(model.promptAttempt(text: "deploy", attachments: []))
        #expect(second.commandID != first.commandID)
        model.promptHanded(second)
        model.promptSettled(second)
        model.apply(event(2, at: 2, #""kind":"prompt.state","command_id":"\#(second.commandID)","state":"rejected","reason":"queue full""#), live: true)
        #expect(model.failure(of: second.commandID)?.count == 2)
    }

    @Test func aDeniedToolIsMarked() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        model.apply(event(1, at: 1, #""kind":"tool.started","tool_use_id":"t1","name":"Bash","summary":"Bash: rm","input":{}"#), live: true)
        model.apply(event(2, at: 2, #""kind":"approval.requested","n":1,"tool":"Bash","summary":"Bash: rm","input":{},"options":["allow","deny"],"wait_until":9999999999999,"displayable":true,"digest":"d""#), live: true)
        model.apply(event(3, at: 3, #""kind":"approval.resolved","n":1,"decision":"deny""#), live: true)
        let tool = model.items.compactMap { if case .tool(let t) = $0.kind { t } else { nil } }.first
        #expect(tool?.ok == false)
        #expect(tool?.denied == true)
    }

    @Test func aReplyReadBeforeStopShowsOnce() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        model.apply(event(1, at: 1, #""kind":"message.assistant","final":false,"markdown":"Looking.""#), live: true)
        model.apply(event(2, at: 2, #""kind":"message.assistant","final":false,"markdown":"All done.""#), live: true)
        // A notice between them doesn't keep it from showing once.
        model.apply(event(3, at: 3, #""kind":"prompt.state","command_id":"x","state":"queued","position":1"#), live: true)
        model.apply(event(4, at: 4, #""kind":"message.assistant","final":true,"markdown":"All done.\n""#), live: true)
        let shown = model.items.compactMap { item -> String? in
            guard case let .assistant(markdown, final) = item.kind else { return nil }
            return "\(final ? "final" : "text"): \(markdown)"
        }
        #expect(shown == ["text: Looking.", "final: All done.\n"])
        #expect(model.latestReply?.markdown == "All done.\n")
    }

    @Test func aDeniedToolIsNoLongerRunning() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        model.apply(event(1, at: 1, #""kind":"turn.updated","state":"running","gen":1,"origin":"device""#), live: true)
        model.apply(event(2, at: 2, #""kind":"tool.started","tool_use_id":"t1","name":"Bash","summary":"Bash: rm -rf build","input":{}"#), live: true)
        model.apply(event(3, at: 3, #""kind":"turn.updated","state":"awaiting_approval","gen":1,"origin":"device""#), live: true)
        model.apply(event(4, at: 4, #""kind":"approval.requested","n":3,"tool":"Bash","summary":"Bash: rm -rf build","input":{},"options":["allow","deny"]"#), live: true)
        model.apply(event(5, at: 5, #""kind":"approval.resolved","n":3,"decision":"deny","by":"phone""#), live: true)
        model.apply(event(6, at: 6, #""kind":"turn.updated","state":"running","gen":1,"origin":"device""#), live: true)
        #expect(model.activity == .thinking)
        // Its card no longer shows it running either.
        let card = model.items.compactMap { item -> TimelineItem.Tool? in
            if case .tool(let t) = item.kind { t } else { nil }
        }.first
        #expect(card?.ok == false)
    }

    @Test func aResetHistoryForgetsTheTurn() throws {
        let model = try SessionModel.told(summary(lastSeq: 0))
        model.apply(event(1, at: 1_000, #""kind":"turn.updated","state":"running","gen":1,"origin":"device""#), live: true)
        model.apply(event(2, at: 2_000, #""kind":"tool.started","tool_use_id":"t1","name":"Bash","summary":"Bash: ls","input":{}"#), live: true)
        model.reset(summary(turn: "running", lastSeq: 0))
        // Still running, as far as this side knew: timed from now until the Mac says more.
        #expect(model.activity == .thinking)
        #expect(model.activitySince != nil)
        model.apply(event(1, at: 5_000, #""kind":"turn.updated","state":"running","gen":1,"origin":"device""#), live: true)
        #expect(model.activity == .thinking)
        #expect(model.activitySince == Date(timeIntervalSince1970: 5))
    }
}
