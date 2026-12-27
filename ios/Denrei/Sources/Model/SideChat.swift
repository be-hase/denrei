import DenreiKit
import Foundation

/// A session's side chat (docs/spec/07-ios-app.md#side-chat): what was asked beside the
/// conversation, and answered. The Mac's log has it all, so it comes again with the replay,
/// and every device shows the same one.
@MainActor
@Observable
final class SideChat {
    struct Exchange: Identifiable, Equatable {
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
        case failed(String)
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
    var offered = false
    /// The sheet's draft, kept while it is closed.
    var draft = ""
    /// The sheet is on screen: what comes in the side chat it shows is seen.
    var shown = false {
        didSet {
            if shown { return seen() }
            // One opened for its answer was a visit: next time the latest shows again.
            if visiting { current = all.last?.side }
            visiting = false
        }
    }
    /// The sheet shows a side chat for its answer (`openUnread`), not the latest one.
    private var visiting = false
    /// The side chats an answer came in that hasn't been seen, the latest last.
    private var unseen: [String] = []
    /// An answer came that hasn't been seen.
    var unread: Bool { !unseen.isEmpty }
    /// The questions of all side chats not cleared, oldest first.
    private var all: [Exchange] = []
    /// The side chat shown and asked in; nil: none yet.
    private var current: String?
    /// The side chat the Mac is asked to forget, until it has.
    private(set) var clearing: String?
    /// The side chats cleared: what still comes of one is past.
    private var cleared: Set<String> = []
    /// The questions whose answer is news also when the replay brings it: those asked here
    /// since the app started, and those on their way as the connection was lost.
    private var awaited: Set<String> = []

    /// What the sheet shows.
    var exchanges: [Exchange] { all.filter { $0.side == current } }
    /// The question whose answer is on its way.
    var asking: Exchange? { all.last { $0.side == current && !$0.state.over } }

    /// Shows the side chat that was answered last and hasn't been seen, if there is one.
    func openUnread() {
        guard let side = unseen.last else { return }
        visiting = side != all.last?.side
        current = side
        if shown { seen() }
    }

    private func seen() {
        unseen.removeAll { $0 == current }
    }

    /// A question for the sheet to ask once an answer is in: after what is written there already.
    func addToDraft(_ question: String) {
        let written = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        draft = written.isEmpty ? question : written + "\n\n" + question
    }

    /// How many questions were asked here: the chat goes to each, however soon the Mac has it.
    private(set) var asked = 0

    /// A question asked here: what `side.ask` names. One asked while the side chat is being
    /// cleared begins another.
    func begin(_ question: String) -> Exchange {
        asked += 1
        let side = current == clearing ? UUIDv7.make() : current ?? UUIDv7.make()
        current = side
        let exchange = Exchange(id: UUIDv7.make(), side: side, question: question, state: .sending)
        all.append(exchange)
        awaited.insert(exchange.id)
        return exchange
    }

    /// The question didn't get to the Mac, or the Mac refused it. One the Mac says it has
    /// (its answer was lost, not the question) goes on.
    func failed(_ id: String, _ why: String) {
        update(id) { if $0 == .sending { $0 = .failed(why) } }
    }

    /// Takes a question away that failed or was stopped, to ask it again.
    func remove(_ id: String) {
        all.removeAll { $0.id == id && $0.state.over }
    }

    /// The side chat is to be over: its id, for the Mac to forget it, if anything was asked in it
    /// and it isn't being cleared already. It stays until the Mac has it (`cleared`), as another
    /// device shows it until then too.
    func clear() -> String? {
        guard let side = current, clearing == nil else { return nil }
        clearing = side
        return side
    }

    /// The Mac forgot it: the next question begins another.
    func cleared(_ side: String) { forget(side) }

    /// The Mac didn't say that it forgot it. Whether it is still here: the Mac's log may have told.
    func notCleared(_ side: String) -> Bool {
        guard clearing == side else { return false }
        clearing = nil
        return true
    }

    private func forget(_ side: String) {
        if clearing == side { clearing = nil }
        cleared.insert(side)
        all.removeAll { $0.side == side }
        if current == side { current = nil }
        unseen.removeAll { $0 == side }
    }

    /// A replay begins: what is on its way now may have been answered meanwhile.
    func catchingUp() {
        awaited.formUnion(all.filter { !$0.state.over }.map(\.id))
    }

    /// Another history (`SessionModel.noteGap`).
    func reset() {
        all = []
        current = nil
        clearing = nil
        unseen = []
    }

    /// What the Mac says of a question. `live`: not from the replay.
    func apply(_ update: SideUpdate, live: Bool) {
        guard !cleared.contains(update.side) else { return }
        switch update.state {
        case .cleared:
            forget(update.side)
        case .asking:
            if all.contains(where: { $0.id == update.commandID }) {
                self.update(update.commandID) { $0 = .asking(nil) }
                return
            }
            all.append(Exchange(id: update.commandID, side: update.side, question: update.question ?? "", state: .asking(nil)))
            // The latest side chat, whichever device began it, unless this one is in another.
            if !shown || current == nil { current = update.side }
        case .answered:
            self.update(update.commandID) { $0 = .answered(update.answer ?? "") }
            // It may have been answered while the Mac wasn't connected.
            guard live || awaited.contains(update.commandID), !(shown && update.side == current),
                  all.contains(where: { $0.id == update.commandID }) else { return }
            unseen.removeAll { $0 == update.side }
            unseen.append(update.side)
        case .failed:
            let why = update.reason?.userText ?? ""
            self.update(update.commandID) { $0 = .failed(why) }
        case .cancelled:
            self.update(update.commandID) { $0 = .stopped }
        }
    }

    /// The answer so far.
    func apply(_ partial: SidePartial) {
        update(partial.commandID) { if case .asking = $0 { $0 = .asking(partial.text) } }
    }

    private func update(_ id: String, _ change: (inout State) -> Void) {
        guard let i = all.lastIndex(where: { $0.id == id }) else { return }
        change(&all[i].state)
    }

    /// An answer as a quote, for the session's composer.
    static func quote(_ answer: String) -> String {
        answer.trimmingCharacters(in: .whitespacesAndNewlines).split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
            .map { $0.isEmpty ? ">" : "> " + $0 }.joined(separator: "\n") + "\n\n"
    }
}

extension HostConnection {
    /// Asks `question` in the session's side chat.
    func ask(_ question: String, beside session: SessionModel) {
        let exchange = session.side.begin(question)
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
            session.side.cleared(side)
        } catch {
            if session.side.notCleared(side) { throw error }
        }
    }
}
