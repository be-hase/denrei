@testable import DenreiKit
import Foundation
import Testing

@testable import Denrei

/// A session's side chat, as the Mac's events and this device's questions make it.
@MainActor
struct SideChatTests {
    private static let summary = #"{"id":"claude:a","agent":"claude","cwd":"/w","surface":"launched","rc":true,"status":"active","turn":"idle","launch":{"id":"k"}}"#

    private func side() throws -> SideChat { try SessionModel.told(Self.summary).side }

    private func update(_ side: String, _ id: String, _ state: String, _ more: String = "") -> String {
        #""kind":"side.updated","side":"\#(side)","command_id":"\#(id)","state":"\#(state)"\#(more)"#
    }

    @Test func aQuestionAskedHereIsAnswered() throws {
        let side = try side()
        side.shown = true
        let asked = try #require(side.begin("Why?"))
        #expect(side.asking?.id == asked.id && side.exchanges.map(\.state) == [.sending])
        side.apply(update(asked.side, asked.id, "asking", #","question":"Why?""#), live: true)
        side.applyPartial(asked.id, "Because")
        #expect(side.exchanges.map(\.state) == [.asking("Because")])
        side.apply(update(asked.side, asked.id, "answered", #","answer":"Because.""#), live: true)
        // A part that comes late changes nothing.
        side.applyPartial(asked.id, "Becau")
        #expect(side.exchanges.map(\.state) == [.answered("Because.")])
        #expect(side.asking == nil && !side.unread)
        // The next goes on in it.
        #expect(side.begin("And?")?.side == asked.side)
    }

    @Test func aQuestionWhoseResultWasLostGoesOnIfTheMacHasIt() throws {
        let side = try side()
        let asked = try #require(side.begin("Why?"))
        side.failed(asked.id, .plain("The connection was lost."))
        #expect(side.exchanges.map(\.state) == [.failed(.plain("The connection was lost."))])
        // Connected again: the replay has it, and the answer that came meanwhile.
        side.apply(update(asked.side, asked.id, "asking", #","question":"Why?""#), live: false)
        #expect(side.asking?.id == asked.id)
        side.failed(asked.id, .plain("late"))
        side.apply(update(asked.side, asked.id, "answered", #","answer":"So.""#), live: false)
        #expect(side.exchanges.map(\.state) == [.answered("So.")])
        #expect(side.unread, "it came while the sheet was closed")
        side.shown = true
        #expect(!side.unread)
    }

    /// The chat goes to what was asked here, also when the Mac has it before it was shown; not to
    /// another device's question.
    @Test func whatIsAskedHereIsCounted() throws {
        let side = try side()
        let asked = try #require(side.begin("Why?"))
        side.apply(update(asked.side, asked.id, "asking", #","question":"Why?""#), live: true)
        #expect(side.asked == 1)
        side.apply(update(asked.side, "c9", "asking", #","question":"Else?""#), live: true)
        #expect(side.asked == 1)
    }

    @Test func theLatestSideChatShowsWhicheverDeviceBeganIt() throws {
        let side = try side()
        side.apply(update("s1", "c1", "asking", #","question":"One?""#), live: false)
        side.apply(update("s1", "c1", "answered", #","answer":"1""#), live: false)
        #expect(!side.unread, "history isn't news")
        side.apply(update("s2", "c2", "asking", #","question":"Two?""#), live: true)
        #expect(side.exchanges.map(\.question) == ["Two?"])
        // While this device shows one, another device's doesn't take its place.
        side.shown = true
        side.apply(update("s3", "c3", "asking", #","question":"Three?""#), live: true)
        #expect(side.exchanges.map(\.question) == ["Two?"])
        side.apply(update("s2", "c4", "cleared"), live: true)
        #expect(side.exchanges.isEmpty)
    }

    @Test func whatAnswersInAnotherSideChatStaysUnreadUntilThatOneIsShown() throws {
        let side = try side()
        for (chat, id) in [("s1", "c1"), ("s2", "c2")] {
            side.apply(update(chat, id, "asking", #","question":"In \#(chat)?""#), live: true)
        }
        side.shown = true
        #expect(side.exchanges.map(\.question) == ["In s2?"])
        // The one shown is seen; the other isn't, though the sheet is open.
        side.apply(update("s2", "c2", "answered", #","answer":"2""#), live: true)
        #expect(!side.unread)
        side.apply(update("s1", "c1", "answered", #","answer":"1""#), live: true)
        #expect(side.unread)
        side.shown = false
        side.shown = true
        #expect(side.unread, "the sheet shows the other one")
        // The button opens the one that answered.
        side.openUnread()
        #expect(side.exchanges.map(\.question) == ["In s1?"] && !side.unread)
        side.openUnread()
        #expect(side.exchanges.map(\.question) == ["In s1?"])
        // The next time, the latest shows again; and stays, once asked in.
        side.shown = false
        side.shown = true
        #expect(side.exchanges.map(\.question) == ["In s2?"])
    }

    @Test func whatIsAskedInAnOlderOneMakesItTheLatest() throws {
        let side = try side()
        for (chat, id) in [("s1", "c1"), ("s2", "c2")] {
            side.apply(update(chat, id, "asking", #","question":"In \#(chat)?""#), live: true)
        }
        side.apply(update("s1", "c1", "answered", #","answer":"1""#), live: true)
        side.openUnread()
        side.shown = true
        #expect(side.begin("More?")?.side == "s1")
        side.shown = false
        #expect(side.exchanges.map(\.question) == ["In s1?", "More?"])
    }

    @Test func anAnswerThatCameWhileAwayToAQuestionOnItsWayIsNews() throws {
        let side = try side()
        // Another device's question, known to be on its way as the connection is lost.
        side.apply(update("s1", "c1", "asking", #","question":"One?""#), live: true)
        side.session.welcomed(Self.summary)
        side.apply(update("s1", "c1", "answered", #","answer":"1""#), live: false)
        #expect(side.unread)
        side.shown = true
        side.shown = false
        // One both asked and answered meanwhile isn't: nothing here waited for it.
        side.session.welcomed(Self.summary)
        side.apply(update("s1", "c2", "asking", #","question":"Two?""#), live: false)
        side.apply(update("s1", "c2", "answered", #","answer":"2""#), live: false)
        #expect(!side.unread)
    }

    @Test func aClearedOneIsPast() throws {
        let side = try side()
        #expect(side.clear() == nil)
        let asked = try #require(side.begin("Why?"))
        #expect(side.clear() == asked.side)
        side.forget(asked.side)
        side.apply(update(asked.side, asked.id, "asking", #","question":"Why?""#), live: true)
        side.apply(update(asked.side, asked.id, "answered", #","answer":"So.""#), live: true)
        #expect(side.exchanges.isEmpty && !side.unread)
        #expect(side.begin("Again?")?.side != asked.side)
    }

    private func session(_ hosts: FakeHosts) throws -> SessionModel {
        let host = hosts.connection
        host.demo([Data(#"{"t":"welcome","clock":1,"host":{"name":"mac"},"sessions":[{"id":"claude:a","agent":"claude","cwd":"/w","surface":"launched","rc":true,"status":"active","turn":"idle","launch":{"id":"k"}}]}"#.utf8)],
                  path: .local)
        return try #require(host.sessions["claude:a"])
    }

    /// New Side Chat: the side chat goes once the Mac has forgotten it, and stays, with why, when
    /// the Mac never got the command.
    @Test func itStaysUntilTheMacHasClearedIt() async throws {
        let hosts = FakeHosts()
        let session = try session(hosts), host = hosts.connection, side = session.side
        side.apply(update("s1", "c1", "asking", #","question":"One?""#), live: true)
        side.apply(update("s1", "c1", "answered", #","answer":"1""#), live: true)
        // Not connected: nothing is sent.
        await #expect(throws: ConnectionFailed.self) { try await host.clearSideChat(of: session) }
        #expect(side.exchanges.map(\.question) == ["One?"] && side.clearing == nil)
        // The next question still goes on in it.
        #expect(side.clear() == "s1")
        // What is asked while it is being cleared isn't lost with it.
        let next = try #require(side.begin("Two?"))
        #expect(next.side != "s1")
        side.forget("s1")
        #expect(side.exchanges.map(\.question) == ["Two?"])
        // The Mac has it.
        var sent: [Command.Op] = []
        host.demoAnswer = { op in
            sent.append(op)
            return try? JSONDecoder().decode(CommandResult.self, from: Data(#"{"t":"result","ok":true}"#.utf8))
        }
        try await host.clearSideChat(of: session)
        #expect(side.exchanges.isEmpty && sent.count == 1)
        guard case .sideClear("claude:a", next.side)? = sent.first else { Issue.record("not a side.clear"); return }
        // Its answer was lost, but its log told that it is cleared: that is no failure.
        let last = try #require(side.begin("Three?"))
        #expect(side.clear() == last.side)
        side.apply(update(last.side, "c9", "cleared"), live: true)
        #expect(!side.notCleared(last.side) && side.exchanges.isEmpty)
    }

    /// `/btw` while an answer is on its way: its question waits in the sheet, after what is written
    /// there.
    @Test func aQuestionFromTheComposerDoesntReplaceTheOneBeingWritten() throws {
        let hosts = FakeHosts()
        let session = try session(hosts), host = hosts.connection, side = session.side
        host.demoAnswer = { _ in try? JSONDecoder().decode(CommandResult.self, from: Data(#"{"t":"result","ok":true}"#.utf8)) }
        side.apply(update("s1", "c1", "asking", #","question":"One?""#), live: true)
        host.askOrKeep("Which file?", beside: session)
        #expect(side.draft == "Which file?")
        side.draft = "And why? "
        host.askOrKeep("Which file?", beside: session)
        #expect(side.draft == "And why?\n\nWhich file?" && side.exchanges.count == 1)
        // With nothing on its way it is asked, and what is written stays.
        side.apply(update("s1", "c1", "answered", #","answer":"1""#), live: true)
        host.askOrKeep("Which line?", beside: session)
        #expect(side.exchanges.map(\.question) == ["One?", "Which line?"] && side.draft == "And why?\n\nWhich file?")
    }

    @Test func oneThatFailedOrWasStoppedCanBeAskedAgain() throws {
        let side = try side()
        side.apply(update("s1", "c1", "asking", #","question":"One?""#), live: true)
        side.remove("c1")
        #expect(side.exchanges.count == 1, "it is still on its way")
        side.apply(update("s1", "c1", "failed", #","reason":"it didn't finish in time","detail":{"code":"command_slow"}"#), live: true)
        #expect(side.exchanges.map { if case .failed(let why) = $0.state { why.text } else { "" } }
            == [MacText("", detail: .object(["code": .string("command_slow")])).userText])
        side.remove("c1")
        #expect(side.exchanges.isEmpty)
        side.apply(update("s1", "c2", "asking", #","question":"Two?""#), live: true)
        side.apply(update("s1", "c2", "cancelled"), live: true)
        #expect(side.exchanges.map(\.state) == [.stopped])
    }

    @Test func anAnswerIsQuoted() {
        #expect(SideChat.quote("One.\n\nTwo.\n") == "> One.\n>\n> Two.\n\n")
        #expect(SideChat.quote("One.\r\nTwo.") == "> One.\n> Two.\n\n")
    }
}

@MainActor
extension SideChat {
    /// The next event of its session.
    fileprivate func apply(_ fields: String, live: Bool) {
        let seq = session.lastSeq + 1
        session.apply(#"{"t":"event","s":"\#(session.id)","seq":\#(seq),"at":\#(seq),\#(fields)}"#, live: live)
    }

    /// The answer to `id` so far.
    fileprivate func applyPartial(_ id: String, _ text: String) {
        let side = exchanges.last { $0.id == id }?.side ?? ""
        session.apply(#"{"t":"side.partial","s":"\#(session.id)","side":"\#(side)","command_id":"\#(id)","text":"\#(text)"}"#, live: true)
    }
}
