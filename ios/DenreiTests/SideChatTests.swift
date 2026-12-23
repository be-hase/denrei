import DenreiKit
import Foundation
import Testing

@testable import Denrei

/// A session's side chat, as the Mac's events and this device's questions make it.
@MainActor
struct SideChatTests {
    private func update(_ side: String, _ id: String, _ state: String, _ more: String = "") throws -> SideUpdate {
        let json = #"{"side":"\#(side)","command_id":"\#(id)","state":"\#(state)"\#(more)}"#
        return try JSONDecoder().decode(SideUpdate.self, from: Data(json.utf8))
    }

    private func partial(_ id: String, _ text: String) throws -> SidePartial {
        try JSONDecoder().decode(
            SidePartial.self, from: Data(#"{"s":"claude:a","side":"s1","command_id":"\#(id)","text":"\#(text)"}"#.utf8))
    }

    @Test func aQuestionAskedHereIsAnswered() throws {
        let side = SideChat()
        side.shown = true
        let asked = side.begin("Why?")
        #expect(side.asking?.id == asked.id && side.exchanges.map(\.state) == [.sending])
        try side.apply(update(asked.side, asked.id, "asking", #","question":"Why?""#), live: true)
        try side.apply(partial(asked.id, "Because"))
        #expect(side.exchanges.map(\.state) == [.asking("Because")])
        try side.apply(update(asked.side, asked.id, "answered", #","answer":"Because.""#), live: true)
        // A part that comes late changes nothing.
        try side.apply(partial(asked.id, "Becau"))
        #expect(side.exchanges.map(\.state) == [.answered("Because.")])
        #expect(side.asking == nil && !side.unread)
        // The next goes on in it.
        #expect(side.begin("And?").side == asked.side)
    }

    @Test func aQuestionWhoseResultWasLostGoesOnIfTheMacHasIt() throws {
        let side = SideChat()
        let asked = side.begin("Why?")
        side.failed(asked.id, "The connection was lost.")
        #expect(side.exchanges.map(\.state) == [.failed("The connection was lost.")])
        // Connected again: the replay has it, and the answer that came meanwhile.
        try side.apply(update(asked.side, asked.id, "asking", #","question":"Why?""#), live: false)
        #expect(side.asking?.id == asked.id)
        side.failed(asked.id, "late")
        try side.apply(update(asked.side, asked.id, "answered", #","answer":"So.""#), live: false)
        #expect(side.exchanges.map(\.state) == [.answered("So.")])
        #expect(side.unread, "it came while the sheet was closed")
        side.shown = true
        #expect(!side.unread)
    }

    @Test func theLatestSideChatShowsWhicheverDeviceBeganIt() throws {
        let side = SideChat()
        try side.apply(update("s1", "c1", "asking", #","question":"One?""#), live: false)
        try side.apply(update("s1", "c1", "answered", #","answer":"1""#), live: false)
        #expect(!side.unread, "history isn't news")
        try side.apply(update("s2", "c2", "asking", #","question":"Two?""#), live: true)
        #expect(side.exchanges.map(\.question) == ["Two?"])
        // While this device shows one, another device's doesn't take its place.
        side.shown = true
        try side.apply(update("s3", "c3", "asking", #","question":"Three?""#), live: true)
        #expect(side.exchanges.map(\.question) == ["Two?"])
        try side.apply(update("s2", "c4", "cleared"), live: true)
        #expect(side.exchanges.isEmpty)
    }

    @Test func whatAnswersInAnotherSideChatStaysUnreadUntilThatOneIsShown() throws {
        let side = SideChat()
        for (chat, id) in [("s1", "c1"), ("s2", "c2")] {
            try side.apply(update(chat, id, "asking", #","question":"In \#(chat)?""#), live: true)
        }
        side.shown = true
        #expect(side.exchanges.map(\.question) == ["In s2?"])
        // The one shown is seen; the other isn't, though the sheet is open.
        try side.apply(update("s2", "c2", "answered", #","answer":"2""#), live: true)
        #expect(!side.unread)
        try side.apply(update("s1", "c1", "answered", #","answer":"1""#), live: true)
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
        let side = SideChat()
        for (chat, id) in [("s1", "c1"), ("s2", "c2")] {
            try side.apply(update(chat, id, "asking", #","question":"In \#(chat)?""#), live: true)
        }
        try side.apply(update("s1", "c1", "answered", #","answer":"1""#), live: true)
        side.openUnread()
        side.shown = true
        #expect(side.begin("More?").side == "s1")
        side.shown = false
        #expect(side.exchanges.map(\.question) == ["In s1?", "More?"])
    }

    @Test func anAnswerThatCameWhileAwayToAQuestionOnItsWayIsNews() throws {
        let side = SideChat()
        // Another device's question, known to be on its way as the connection is lost.
        try side.apply(update("s1", "c1", "asking", #","question":"One?""#), live: true)
        side.catchingUp()
        try side.apply(update("s1", "c1", "answered", #","answer":"1""#), live: false)
        #expect(side.unread)
        side.shown = true
        side.shown = false
        // One both asked and answered meanwhile isn't: nothing here waited for it.
        side.catchingUp()
        try side.apply(update("s1", "c2", "asking", #","question":"Two?""#), live: false)
        try side.apply(update("s1", "c2", "answered", #","answer":"2""#), live: false)
        #expect(!side.unread)
    }

    @Test func aClearedOneIsPast() throws {
        let side = SideChat()
        #expect(side.clear() == nil)
        let asked = side.begin("Why?")
        #expect(side.clear() == asked.side)
        try side.apply(update(asked.side, asked.id, "asking", #","question":"Why?""#), live: true)
        try side.apply(update(asked.side, asked.id, "answered", #","answer":"So.""#), live: true)
        #expect(side.exchanges.isEmpty && !side.unread)
        #expect(side.begin("Again?").side != asked.side)
    }

    @Test func oneThatFailedOrWasStoppedCanBeAskedAgain() throws {
        let side = SideChat()
        try side.apply(update("s1", "c1", "asking", #","question":"One?""#), live: true)
        side.remove("c1")
        #expect(side.exchanges.count == 1, "it is still on its way")
        try side.apply(update("s1", "c1", "failed", #","reason":"it didn't finish in time","detail":{"code":"command_slow"}"#), live: true)
        #expect(side.exchanges.map(\.state) == [.failed(MacText("", detail: .object(["code": .string("command_slow")])).userText)])
        side.remove("c1")
        #expect(side.exchanges.isEmpty)
        try side.apply(update("s1", "c2", "asking", #","question":"Two?""#), live: true)
        try side.apply(update("s1", "c2", "cancelled"), live: true)
        #expect(side.exchanges.map(\.state) == [.stopped])
    }

    @Test func anAnswerIsQuoted() {
        #expect(SideChat.quote("One.\n\nTwo.\n") == "> One.\n>\n> Two.\n\n")
    }
}
