import DenreiKit
import Foundation

/// A session's side chat (docs/spec/07-ios-app.md#side-chat): what was asked beside the
/// conversation, and answered. The Mac's log has it all, so it comes again with the replay,
/// and every device shows the same one.
@MainActor
@Observable
final class SideChat {
    struct Exchange: Identifiable, Equatable, Decodable {
        /// The command that asked it.
        let id: String
        let side: String
        var question: String
        var state: State
    }

    enum State: Equatable {
        /// On its way to the Mac.
        case sending
        /// Asked: the answer so far, when the agent shows it as it writes (Codex).
        case asking(String?)
        /// Markdown.
        case answered(String)
        /// Why.
        case failed(Said)
        case stopped

        /// Nothing more comes.
        var over: Bool {
            switch self {
            case .sending, .asking: false
            case .answered, .failed, .stopped: true
            }
        }
    }

    /// The Mac answers side questions (`Welcome.Host.sideChat`).
    private(set) var offered = false
    /// The sheet's draft, kept while it is closed.
    var draft = ""
    /// The sheet is on screen: what comes in the side chat it shows is seen.
    var shown = false {
        didSet { does(CoreCall("side_shown", ["on": shown])) }
    }
    /// An answer came that hasn't been seen.
    private(set) var unread = false
    /// The side chat the Mac is asked to forget, until it has.
    private(set) var clearing: String?
    /// How many questions were asked here: the chat goes to each, however soon the Mac has it.
    private(set) var asked = 0
    /// What the sheet shows.
    private(set) var exchanges: [Exchange] = []
    /// The question whose answer is on its way.
    var asking: Exchange? { exchanges.last { !$0.state.over } }

    /// The session it is beside, which has the core do what is done here.
    @ObservationIgnored unowned let session: SessionModel

    init(of session: SessionModel) { self.session = session }

    private func does(_ what: CoreCall) { session.does(what) }

    /// Shows the side chat that was answered last and hasn't been seen, if there is one.
    func openUnread() { does(CoreCall("side_unread")) }

    /// A question for the sheet to ask once an answer is in: after what is written there already.
    func addToDraft(_ question: String) {
        let written = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        draft = written.isEmpty ? question : written + "\n\n" + question
    }

    /// A question asked here: what `side.ask` names. One asked while the side chat is being
    /// cleared begins another.
    func begin(_ question: String) -> Exchange? { session.did(CoreCall("side_begin", ["question": question])) }

    /// The question didn't get to the Mac, or the Mac refused it. One the Mac says it has
    /// (its answer was lost, not the question) goes on.
    func failed(_ id: String, _ why: String) { does(CoreCall("side_failed", ["id": id, "why": why])) }

    /// Takes a question away that failed or was stopped, to ask it again.
    func remove(_ id: String) { does(CoreCall("side_remove", ["id": id])) }

    /// The side chat is to be over: its id, for the Mac to forget it, if anything was asked in it
    /// and it isn't being cleared already. It stays until the Mac has it (`forget`), as another
    /// device shows it until then too.
    func clear() -> String? { session.did(CoreCall("side_clear")) }

    /// The Mac forgot it: the next question begins another.
    func forget(_ side: String) { does(CoreCall("side_forget", ["side": side])) }

    /// The Mac didn't say that it forgot it. Whether it is still here: the Mac's log may have told.
    func notCleared(_ side: String) -> Bool { session.did(CoreCall("side_not_cleared", ["side": side])) ?? false }

    /// An answer as a quote, for the session's composer.
    static func quote(_ answer: String) -> String {
        answer.trimmingCharacters(in: .whitespacesAndNewlines).split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
            .map { $0.isEmpty ? ">" : "> " + $0 }.joined(separator: "\n") + "\n\n"
    }
}

extension SideChat: CoreMirror {
    static func setter(_ name: CoreObject.Name, _ fields: CoreObject) throws -> Setter? {
        switch name.stringValue {
        case "side": try set(\.exchanges, name, fields)
        case "side_offered": try set(\.offered, name, fields)
        case "side_unread": try set(\.unread, name, fields)
        case "side_clearing": try set(\.clearing, name, fields)
        case "side_asked": try set(\.asked, name, fields)
        default: nil
        }
    }
}

extension SideChat.State: Decodable {
    init(from decoder: any Decoder) throws {
        if let name = try? decoder.singleValueContainer().decode(String.self) {
            self = name == "stopped" ? .stopped : .sending
            return
        }
        let o = try CoreObject(decoder)
        self = if o.has("asking") {
            .asking(try o.some("asking"))
        } else if let answer: String = try o.some("answered") {
            .answered(answer)
        } else {
            .failed(try o("failed"))
        }
    }
}

extension HostConnection {
    /// Asks `question` in the session's side chat.
    func ask(_ question: String, beside session: SessionModel) {
        guard let exchange = session.side.begin(question) else { return }
        Task {
            do {
                try await send(.sideAsk(session: session.id, side: exchange.side, text: question), commandID: exchange.id)
            } catch {
                session.side.failed(exchange.id, error.userText)
            }
        }
    }

    /// `/btw`'s question: asked at once, or, one at a time, left in the sheet's draft while an
    /// answer is on its way. What is written there stays either way.
    func askOrKeep(_ question: String, beside session: SessionModel) {
        if session.side.asking == nil { ask(question, beside: session) } else { session.side.addToDraft(question) }
    }

    /// Gives up the question on its way in the session's side chat.
    func stopAsking(beside session: SessionModel) async throws {
        guard let asking = session.side.asking else { return }
        try await send(.sideCancel(session: session.id, side: asking.side, asked: asking.id))
    }

    /// Ends the session's side chat, once the Mac has: the next question begins another. Throws,
    /// with the side chat as it was, when the Mac didn't get it.
    func clearSideChat(of session: SessionModel) async throws {
        guard let side = session.side.clear() else { return }
        do {
            try await send(.sideClear(session: session.id, side: side))
            session.side.forget(side)
        } catch {
            if session.side.notCleared(side) { throw error }
        }
    }
}
