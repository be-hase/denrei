import DenreiKit
import Foundation

// Going on with a conversation from this device (docs/spec/07-ios-app.md#resuming): a launch
// (`launch.start`) with `resume`, the id of the agent's conversation, in its directory.

/// A past conversation of an agent in a directory, as `launch.history` lists it.
struct PastConversation: Identifiable, Equatable, Decodable {
    /// What `resume` is sent as: Claude Code's session id, Codex's thread id.
    let id: String
    /// Its title, or the start of its first prompt; nil when the agent has none.
    let title: String?
    /// When it was last used.
    let updated: Date?
    /// Whether it may be picked: nothing has it, the Mac can close the terminal that does, or it
    /// can be read here.
    let available: Bool
    /// Open at the Mac (`at_mac`), so it can't be resumed until it is closed there.
    let atMac: Bool
    /// With `atMac`: what has it there. Nil from a Mac that doesn't say.
    let mac: AtMac?
    private let use: Said?
    /// Where it is in use.
    var says: String? { use?.text }

    init(from decoder: any Decoder) throws {
        let o = try CoreObject(decoder)
        id = try o("id")
        title = try o.some("title")
        updated = try o.time("updated")
        available = try o.on("available")
        atMac = try o.on("at_mac")
        mac = try o.some("mac")
        use = try o.some("says")
    }
}

extension [PastConversation] {
    /// Those whose titles have every word of `query`: all, for none.
    func found(by query: String) -> Self {
        guard !isEmpty, !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return self }
        let found: [Bool]? = SessionCore.ask(CoreCall("search", ["query": query, "titles": map(\.name)]))
        return zip(self, found ?? []).filter(\.1).map(\.0)
    }
}

/// The past conversations of the directory picked in New Session, as far as they are loaded, newest
/// first.
struct PastList: Decodable {
    var list: [PastConversation] = []
    /// There is a page after them.
    var more = false
    var loading = false
    private var failed: Said?
    var error: String? { failed?.text }

    init() {}

    private enum CodingKeys: String, CodingKey { case list, more, loading, failed = "error" }
}

/// Past conversations as they are listed: by the day they were last used, newest first.
struct ConversationDay: Identifiable, Equatable {
    enum Day: Hashable { case today, yesterday, earlier }

    var id: Day
    var conversations: [PastConversation]

    /// `conversations` that `query` finds, by day.
    static func days(
        _ conversations: [PastConversation], matching query: String = "", now: Date = .now, calendar: Calendar = .current
    ) -> [ConversationDay] {
        let yesterday = calendar.date(byAdding: .day, value: -1, to: now)
        func day(_ c: PastConversation) -> Day {
            guard let updated = c.updated else { return .earlier }
            // One the Mac's clock puts a little ahead is today's.
            if updated >= calendar.startOfDay(for: now) { return .today }
            return yesterday.map { calendar.isDate(updated, inSameDayAs: $0) } == true ? .yesterday : .earlier
        }
        let shown = conversations.found(by: query)
        let byDay = Dictionary(grouping: shown, by: day)
        return [Day.today, .yesterday, .earlier].compactMap { day in
            byDay[day].map { ConversationDay(id: day, conversations: $0) }
        }
    }
}

extension AtMac: @retroactive Decodable {
    public init(from decoder: any Decoder) throws {
        let value = try decoder.singleValueContainer().decode(JSONValue.self)
        guard let mac = AtMac(value) else {
            throw DecodingError.dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: "nothing at the Mac"))
        }
        self = mac
    }
}

extension HostConnection {
    /// Goes on in a copy of `session`'s conversation, which another Codex has open, with what the
    /// composer has as its first instruction. That stays in the composer until the copy is there, or
    /// for good if it can't be made.
    func continueInCopy(_ session: SessionModel) async {
        guard !session.startingCopy, session.elsewhere != nil else { return }
        session.copyBegins()
        do {
            let draft = session.draft
            let written = session.instruction()
            let uploaded = session.images.isEmpty ? nil : try await session.images.upload(to: self)
            guard var request = session.resumeRequest(settings: session.summary.launchSettings, copy: true) else {
                session.copyFailed(refused: false, attachments: false, why: nil)
                return
            }
            request.prompt = written.text
            request.attachments = uploaded?.ids ?? []
            guard Self.fits(request) else { throw CommandFailed(code: "too_large", message: nil) }
            let commandID = session.copyCommand(request)
            let sent = SessionModel.SentCopy(commandID: commandID, draft: draft, images: uploaded)
            let id = try await launch(request, commandID: commandID, handedOff: { session.copySent(sent) })
            session.copyTaken(id, sent)
        } catch {
            // An image that can't be sent says why itself.
            let why = error is AttachmentTransfer.Failure ? nil : error.words(for: .resume)
            let refused = error as? CommandFailed
            session.copyFailed(refused: refused != nil, attachments: refused?.code == "bad_attachment", why: why)
        }
    }
}
