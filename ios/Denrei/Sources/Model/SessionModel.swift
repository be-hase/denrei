import DenreiKit
import Foundation

/// One row of a session's timeline.
struct TimelineItem: Identifiable {
    enum Kind {
        case user(text: String, origin: Origin, attachments: [Attachment] = [])
        case assistant(markdown: String, final: Bool)
        case tool(Tool)
        case notice(text: String, level: NoticeLevel)
        /// What a command the daemon ran said (`command.output`): its name, its text, the
        /// question it answers (`/btw`), and what the text is: nil for Markdown, `diff` for a
        /// unified diff (`/diff`), another for plain text.
        case output(name: String, markdown: String, title: String? = nil, format: String? = nil)
    }

    struct Tool {
        var id: String?
        var name: String
        var summary: String
        var input: JSONValue
        var diff: String?
        /// What a diff that stands for one not shown says, by code.
        var diffDetail: JSONValue? = nil
        /// nil while running.
        var ok: Bool?
        var excerpt: String?
        /// An image the agent read, or the tool returned.
        var image: Attachment?
        /// Its approval was denied, so it never ran (`ok` is false).
        var denied = false
        /// It doesn't run any more, and nothing tells how it went (`ok` is nil).
        var untold = false
    }

    /// The event's sequence number, or a local id for rows made on this device.
    let id: String
    var at: Date
    var kind: Kind
    /// A device's instruction: its command, whose delivery the row shows.
    var commandID: String? = nil
    /// An instruction that runs a slash command: its name and arguments (its text is what the
    /// agent got).
    var command: PromptCommand? = nil
    /// The files a reply names, which open from its row.
    var files: ReplyFiles? = nil
}

/// The pages and images on the Mac that a reply names, and the event that says so.
struct ReplyFiles: Equatable {
    var session: String
    var seq: Int64
    var files: [NamedFile]

    init?(session: String, seq: Int64, files: [NamedFile]) {
        let files = files.filter { $0.kind != nil }
        guard !files.isEmpty else { return nil }
        self.session = session
        self.seq = seq
        self.files = files
    }
}

/// How far an instruction sent from a device got, as its `prompt.state` events say
/// (docs/spec/05-protocol.md#promptstate).
enum Delivery: Equatable {
    /// Handed to the Mac: no answer yet.
    case sending
    case queued(position: Int?)
    /// Codex: handed to its `Stop` hook; delivered once Codex goes on with it. (A Claude Code
    /// process the Mac runs reports it too, shown as `sending` until it is written.)
    case sent
    case delivered
    /// Handed to the agent, with no sign it got it.
    case unconfirmed
    /// Dropped, or refused: it never reached the agent (its row says why).
    case notDelivered

    var text: String {
        switch self {
        case .sending: String(localized: "Sending…")
        case .queued(let position?): String(localized: "Queued (position \(position))")
        case .queued(nil): String(localized: "Queued")
        case .sent: String(localized: "Sent to Codex")
        case .delivered: String(localized: "Delivered")
        case .unconfirmed: String(localized: "May not have arrived")
        case .notDelivered: String(localized: "Not delivered")
        }
    }

    /// The mark beside its text.
    var symbol: String {
        switch self {
        case .sending, .queued: "clock"
        case .sent: "arrow.up.circle"
        case .delivered: "checkmark.circle"
        case .unconfirmed: "exclamationmark.circle"
        case .notDelivered: "xmark.circle"
        }
    }

    init?(_ state: PromptState, position: Int?) {
        switch state {
        case .queued: self = .queued(position: position)
        case .sent: self = .sent
        case .delivered: self = .delivered
        case .discarded, .rejected: self = .notDelivered
        case .unknown: self = .unconfirmed
        default: return nil
        }
    }
}

/// An instruction sent from this device that hasn't reached the agent yet: shown at the end
/// of the timeline until its `message.user` comes.
struct PendingPrompt: Identifiable, Equatable {
    var commandID: String
    var text: String
    var images: Int
    var delivery: Delivery
    /// The slash command it runs.
    var command: PromptCommand? = nil
    /// How many times the Mac refused it before, sent again with Send Again.
    var failures = 0
    /// Its text isn't all the Mac has of it (masked or shortened): Send Again can't send it.
    var partial = false
    var id: String { "pending-\(commandID)" }
    var isQueued: Bool { if case .queued = delivery { true } else { false } }
}

/// An instruction from this device that the Mac refused or discarded after it was handed over:
/// its row stays, with why, and Send Again.
struct FailedPrompt: Equatable {
    /// Why, as the Mac said; nil when it didn't.
    var reason: String?
    /// How many times it was refused, Send Again included.
    var count: Int
    /// Its images, which Send Again can't send again.
    var images: Int
    /// Its text here isn't all of it.
    var partial = false
    var resendable: Bool { images == 0 && !partial }
}

/// Send Again asked for an instruction's row: the composer sends its text.
struct ResendRequest: Equatable, Identifiable {
    let id = UUID()
    var commandID: String
    var text: String
    var command: PromptCommand? = nil
}

/// What the session's running turn is doing, for the row at the end of its timeline.
enum TurnActivity: Equatable {
    case thinking
    /// The tool that started last and hasn't finished: its name, and what it is about, as
    /// shown (a path relative to the session's directory) and whole, for VoiceOver.
    case tool(name: String, about: String, whole: String)
    case approval
    /// A turn at the Mac waits for an answer there: an approval, or a question.
    case waitingAtMac
    case stopping

    var text: String {
        switch self {
        case .thinking: String(localized: "Thinking…")
        case let .tool(name, about, _): Self.running(name, about)
        case .approval: String(localized: "Waiting for your approval")
        case .waitingAtMac: String(localized: "Waiting for your answer at the Mac")
        case .stopping: String(localized: "Stopping…")
        }
    }

    /// In a few words, for the status line: the tool's name only, as its row says what it is
    /// about.
    var brief: String {
        if case let .tool(name, _, _) = self { return Self.running(name, "") }
        return text
    }

    /// What VoiceOver reads: the same, with the tool's path whole.
    var spoken: String {
        if case let .tool(name, _, whole) = self { return Self.running(name, whole) }
        return text
    }

    private static func running(_ name: String, _ about: String) -> String {
        about.isEmpty ? String(localized: "Running \(name)") : String(localized: "Running \(name): \(about)")
    }

    /// The time since the turn started, to the second: "12 s", "3 min 4 s", "1 h 5 min".
    static func elapsed(_ seconds: Int) -> String {
        let s = max(0, seconds)
        if s < 60 { return String(localized: "\(s) s") }
        if s < 3600 { return String(localized: "\(s / 60) min \(s % 60) s") }
        return String(localized: "\(s / 3600) h \(s / 60 % 60) min")
    }

    /// The same for VoiceOver, to the minute so that it doesn't change every second: empty
    /// in the first minute.
    static func spokenElapsed(_ seconds: Int) -> String {
        let minutes = max(0, seconds) / 60
        guard minutes > 0 else { return "" }
        return Duration.seconds(minutes * 60).formatted(.units(allowed: [.hours, .minutes], width: .wide))
    }
}

/// What the app knows about one session: its summary and timeline.
@MainActor
@Observable
final class SessionModel: Identifiable {
    let id: String
    var summary: SessionSummary {
        didSet {
            // The title the Mac listed may have been the name the user gave: not to come back
            // once that is cleared.
            if summary.label != oldValue.label { conversationTitle = nil }
        }
    }
    private(set) var items: [TimelineItem] = []
    /// The latest final reply that came live (not from history): read aloud when that is on.
    private(set) var latestReply: Reply?
    /// The images of the instruction being written.
    let images = ImageDraft()
    /// The Mac it is of, whose uploads this device keeps copies of.
    var host: KeyID?
    /// What was asked beside the conversation.
    let side = SideChat()
    /// The running turn's generation: a new one means the last turn's tools aren't running.
    private var turnGen: Int64?
    /// The tools running (tool use id, name, summary), the latest last.
    private var running: [(id: String?, name: String, summary: String)] = []
    /// The tool running that started last.
    var currentTool: String? { running.last?.name }
    /// The timeline ends with the row of the tool running, with nothing of this device's after
    /// it: what `activity` says is on screen just above.
    var toolShownLast: Bool {
        guard case .tool? = activity, pending.isEmpty, let last = items.last, case .tool(let tool) = last.kind
        else { return false }
        return tool.ok == nil && !tool.untold && tool.id == running.last?.id
    }
    /// The turn that runs was started in a terminal at the Mac (Codex): Stop ends it there, so
    /// it asks first.
    var stopsAtMac: Bool { stoppable && summary.turnAtMac }
    /// A turn runs that Stop ends.
    var stoppable: Bool {
        (summary.turn == .running || summary.turn == .awaitingApproval) && !summary.aside
    }
    /// Stop, for the turn shown now: one that begins before it gets there isn't stopped.
    var stop: Command.Op { .turnStop(session: id, gen: summary.turnGen ?? turnGen) }
    /// The latest turn was stopped, and none has begun since.
    private(set) var turnStopped = false
    /// When the running turn started: from its `turn.updated` (the Mac's clock), or else when
    /// this device first saw it run.
    private(set) var turnSince: Date?
    /// How far each instruction sent from a device got, by command (the latest 64).
    private(set) var deliveries: [String: Delivery] = [:]
    private var deliveryOrder: [String] = []
    /// This device's instructions not yet delivered, the latest last.
    private(set) var pending: [PendingPrompt] = []
    /// The Mac can take an instruction out of its queue (`Welcome.Host.promptCancel`).
    var cancelsPrompts = false
    /// The instructions Cancel was tapped for, while the Mac hasn't answered.
    private(set) var cancelling: Set<String> = []
    /// Those cancelled from here, whose words come back.
    private var cancelledHere: Set<String> = []

    func cancelBegan(_ commandID: String) {
        cancelling.insert(commandID)
        cancelledHere.insert(commandID)
    }

    func cancelAnswered(_ commandID: String) { cancelling.remove(commandID) }

    /// The Mac took the instruction out of its queue. Cancelled from here, it is in the composer
    /// again, with its images, unless something else was written there meanwhile.
    private func cancelled(_ commandID: String) {
        let sent = handed.first { $0.id == commandID }
        handed.removeAll { $0.id == commandID }
        guard cancelledHere.remove(commandID) != nil, let prompt = pending.first(where: { $0.commandID == commandID }),
              sent != nil || !prompt.partial else { return }
        // Still there as it was sent, when this comes before the answer to its sending: it stays.
        let left = sent.map { draft == $0.draft && images.uploadedIDs == $0.attachments } ?? false
        guard left || images.isEmpty && draft.allSatisfy(\.isWhitespace) else { return }
        if !left { draft = sent?.draft ?? prompt.text }
        droppedIDs = Array((droppedIDs + [commandID]).suffix(32))
        if let sent, !sent.attachments.isEmpty, images.putBack(sent.attachments, from: host) {
            imagesBackIDs = Array((imagesBackIDs + [commandID]).suffix(32))
        }
    }

    /// The instructions whose answer is unknown, all of them: sent again unchanged, each keeps
    /// its command id (and time), so the Mac runs it once, whatever was sent in between.
    private(set) var unansweredPrompts: [UnansweredPrompt] = []

    struct UnansweredPrompt: Equatable {
        var text: String
        var attachments: [String]
        var commandID: String
        var sentAt: Date
        /// The slash command it runs (`prompt.send` `command`).
        var command: PromptCommand? = nil
    }

    /// The unanswered instruction that is the same as this one, if any.
    func unansweredPrompt(text: String, attachments: [String], command: PromptCommand? = nil) -> UnansweredPrompt? {
        unansweredPrompts.first { $0.text == text && $0.attachments == attachments && $0.command == command }
    }

    /// The same instruction among those that were unanswered (`before`) as Send was tapped, if the
    /// Mac has been seen to have it since: sending it now would run it twice.
    func promptSeen(
        since before: [UnansweredPrompt], text: String, attachments: [String], command: PromptCommand? = nil
    ) -> UnansweredPrompt? {
        before.first {
            $0.text == text && $0.attachments == attachments && $0.command == command && !unansweredPrompts.contains($0)
        }
    }

    /// The command for this instruction: the unanswered one if it is the same, else a new one.
    func promptAttempt(
        text: String, attachments: [String], command: PromptCommand? = nil, now: Date = .now
    ) -> UnansweredPrompt {
        if let same = unansweredPrompt(text: text, attachments: attachments, command: command) { return same }
        let attempt = UnansweredPrompt(
            text: text, attachments: attachments, commandID: UUIDv7.make(), sentAt: now, command: command)
        unansweredPrompts.append(attempt)
        return attempt
    }

    /// The composer as an unanswered instruction left it: its words stay there, to be sent again.
    private struct LeftPrompt {
        var commandID: String
        var draft: String
        var images: ImageDraft.Uploaded?
    }
    private var leftPrompts: [LeftPrompt] = []

    /// What the Mac says of instruction `commandID` shows that it has it, which is as good as its
    /// answer: the same words are a new instruction from now on. `gone`: those left in the composer
    /// go, as with the answer, unless the composer was changed since.
    private func promptSeen(_ commandID: String, gone: Bool) {
        unansweredPrompts.removeAll { $0.commandID == commandID }
        guard let i = leftPrompts.firstIndex(where: { $0.commandID == commandID }) else { return }
        let left = leftPrompts.remove(at: i)
        guard gone, draft == left.draft, images.unchanged(since: left.images) else { return }
        draft = ""
        if let sent = left.images { images.clear(sent) }
    }

    /// Answered (or never handed to the channel): a new instruction from now on.
    func promptSettled(_ attempt: UnansweredPrompt) {
        unansweredPrompts.removeAll { $0 == attempt }
    }

    /// Handed to the channel: its text is kept a while, for the composer to have it back if
    /// the Mac drops it (`attachment_gone`), which may be said before or after its result.
    /// Until it is delivered, it shows at the end of the timeline. `draft`: the composer's text, of
    /// which a slash command's is made.
    func promptHanded(_ attempt: UnansweredPrompt, draft: String? = nil) {
        leftPrompts.removeAll { $0.commandID == attempt.commandID }
        if let i = pending.firstIndex(where: { $0.commandID == attempt.commandID }) {
            // Sent again after an unknown outcome.
            if pending[i].delivery == .unconfirmed { pending[i].delivery = .sending }
        } else if deliveries[attempt.commandID] == nil, !items.contains(where: { $0.commandID == attempt.commandID }) {
            var prompt = PendingPrompt(
                commandID: attempt.commandID, text: attempt.text, images: attempt.attachments.count, delivery: .sending,
                command: attempt.command)
            if let resent, resent.text == attempt.text { prompt.failures = resent.count }
            resent = nil
            pending.append(prompt)
            // A queue holds 50, and more may be on their way.
            if pending.count > 64 { pending.removeFirst(pending.count - 64) }
        }
        guard !handed.contains(where: { $0.id == attempt.commandID }) else { return }
        handed.append((attempt.commandID, attempt.text, draft ?? attempt.text, attempt.attachments))
        // Those still waiting stay longest: their words may be asked for.
        if handed.count > 64 {
            handed.remove(at: handed.firstIndex { one in !pending.contains { $0.commandID == one.id } } ?? 0)
        }
    }

    /// The instruction a launch was sent with (`attachments`: the uploads that went with it), which
    /// wasn't delivered: kept as those sent from the composer are.
    func handed(_ commandID: String, _ text: String, attachments: [String]) {
        guard !text.isEmpty || !attachments.isEmpty, !handed.contains(where: { $0.id == commandID }) else { return }
        handed.append((commandID, text, text, attachments))
        guard !pending.contains(where: { $0.commandID == commandID }) else { return }
        pending.append(PendingPrompt(commandID: commandID, text: text, images: attachments.count, delivery: .sending))
    }

    /// Whether an instruction the Mac dropped for `reason` goes back into the composer, rather than
    /// staying as a row that wasn't delivered: an image of it was gone, or another app had just
    /// opened the conversation or archived it, which the card above the composer says. With the latter its images
    /// come back too, and it stays as a row if the composer has no room for them.
    private func comesBack(_ commandID: String, _ state: PromptState, _ reason: MacText?) -> Bool {
        if state == .rejected { return reason?.code == "attachment_gone" }
        guard state == .discarded, ["codex_open_in_app", "codex_archived"].contains(reason?.code),
              let sent = handed.first(where: { $0.id == commandID })
        else { return false }
        guard !sent.attachments.isEmpty else { return true }
        guard images.putBack(sent.attachments, from: host) else { return false }
        imagesBackIDs = Array((imagesBackIDs + [commandID]).suffix(32))
        return true
    }

    /// A copy of the conversation asked for (`HostConnection.continueInCopy`), from when the
    /// request is handed to the channel.
    struct SentCopy {
        var commandID: String
        /// The composer as it was sent with it, which stays until the copy is there.
        var draft: String
        var images: ImageDraft.Uploaded?
    }

    /// Continue in a Copy is under way: from the tap until the copy is there, or couldn't be made.
    var startingCopy = false
    /// Nil once it is known how it went.
    private(set) var sentCopy: SentCopy?
    /// The launch the Mac makes it with.
    private(set) var copying: (launch: String, sent: SentCopy)?
    /// The launch of the copy that is there: its screen opens in place of this one's.
    var copiedTo: String?
    /// Why the copy couldn't be made.
    var copyError: String?
    /// The command it was asked for with, kept while it has no answer.
    var copyAttempts = ResumeAttempts()

    func copySent(_ copy: SentCopy) { sentCopy = copy }

    /// The Mac makes the copy asked for with launch `id`.
    func wait(for id: String) {
        guard let sentCopy else { return }
        copying = (id, sentCopy)
        self.sentCopy = nil
        startingCopy = true
    }

    /// The copy has what was written here.
    func copied() {
        guard let copying else { return }
        if draft == copying.sent.draft { draft = "" }
        if let sent = copying.sent.images { images.clear(sent) }
        copiedTo = copying.launch
        copyOver()
    }

    /// It couldn't be made: what was written stays here. Its images were taken by the launch, so
    /// they are uploaded anew.
    func notCopied(_ why: String) {
        images.forgetUploads()
        copyError = why
        copyOver()
    }

    /// It has its answer: the next one is another request, which the Mac doesn't answer as this one.
    private func copyOver() {
        copying = nil
        sentCopy = nil
        startingCopy = false
        copyAttempts = ResumeAttempts()
    }

    /// The Mac refused it, or it never left.
    func copyRefused() { sentCopy = nil }

    /// The Mac refused the instruction in its result: the composer keeps it and says why, so
    /// no row shows it, and its `prompt.state` (before or after) adds nothing.
    func promptRefused(_ attempt: UnansweredPrompt) {
        pending.removeAll { $0.commandID == attempt.commandID }
        items.removeAll { $0.commandID == attempt.commandID && $0.id.hasPrefix("failed-") }
        refusedIDs = Array((refusedIDs + [attempt.commandID]).suffix(32))
    }

    private var refusedIDs: [String] = []

    /// Instructions the Mac refused or discarded after they were handed over, by command (the
    /// latest 64): their rows show why.
    private(set) var failures: [String: FailedPrompt] = [:]
    /// Send Again asked for, until the composer takes it.
    var resendRequest: ResendRequest?
    /// The failures of an instruction sent again, for its new row.
    private var resent: (text: String, count: Int)?

    /// Send Again on the row of a refused instruction: possible for one without images.
    func requestResend(_ item: TimelineItem) {
        guard let commandID = item.commandID, case .user(let text, _, _) = item.kind,
              let failure = failures[commandID], failure.resendable else { return }
        resendRequest = ResendRequest(commandID: commandID, text: text, command: item.command)
    }

    /// The composer sends it: the old row goes, and the new one counts its failures.
    func resending(_ request: ResendRequest) {
        resendRequest = nil
        resent = (request.text, failures[request.commandID]?.count ?? 0)
        items.removeAll { $0.commandID == request.commandID && $0.id.hasPrefix("failed-") }
    }

    /// The slash commands the session offers, as the Mac last listed them (`commands.list`),
    /// and how getting them goes.
    private(set) var commands: [SlashCommand] = []
    private(set) var commandsState: CommandsState = .notLoaded
    /// When this device got the list.
    private(set) var commandsLoadedAt: Date?
    /// The palette's commands: the session's own, with the ones the app runs itself
    /// (`SlashPalette.merged`).
    var paletteCommands: [SlashCommand] {
        // Nothing goes on in a Codex thread another Codex has, or an archived one.
        SlashPalette.merged(elsewhere == nil && !archived ? commands : commands.filter { $0.name != "compact" },
                            side: side.offered)
    }

    enum CommandsState: Equatable {
        case notLoaded
        case loading
        case loaded
        /// The Mac is too old to list them: the device's own built-ins only.
        case unsupported
        /// Why they couldn't be got (the list got before, if any, stays).
        case failed(String)
    }

    /// The list is older than the Mac keeps one (10 minutes), or there is none: ask again.
    var commandsStale: Bool {
        guard let at = commandsLoadedAt, commandsState == .loaded || commandsState == .unsupported else { return true }
        return Date.now.timeIntervalSince(at) > 600
    }

    func commandsLoading() { commandsState = .loading }

    func commandsLoaded(_ list: [SlashCommand], unsupported: Bool = false, at: Date = .now) {
        commands = list
        commandsState = unsupported ? .unsupported : .loaded
        commandsLoadedAt = at
    }

    func commandsFailed(_ why: String) { commandsState = .failed(why) }

    /// What a notice that can be acted on says by code, by the notice's row
    /// (`NoticeCard.codes`).
    private(set) var noticeDetails: [String: JSONValue] = [:]

    /// Whether the Mac got the instruction isn't known (the connection dropped before its
    /// answer): sent again, it keeps its command. `draft` and `images` are what the composer sent.
    /// False when what the Mac said of it came first: it has it, and this changes nothing.
    @discardableResult
    func promptUnanswered(_ attempt: UnansweredPrompt, draft: String = "", images: ImageDraft.Uploaded? = nil) -> Bool {
        guard unansweredPrompts.contains(attempt) else { return false }
        leftPrompts.append(LeftPrompt(commandID: attempt.commandID, draft: draft, images: images))
        if let i = pending.firstIndex(where: { $0.commandID == attempt.commandID }), pending[i].delivery == .sending {
            pending[i].delivery = .unconfirmed
        }
        return true
    }

    /// The Mac dropped the instruction (its words went back into the composer).
    func dropped(_ commandID: String) -> Bool { droppedIDs.contains(commandID) }

    /// Its images are in the composer again, to be sent anew.
    func imagesBack(_ commandID: String) -> Bool { imagesBackIDs.contains(commandID) }

    private var handed: [(id: String, text: String, draft: String, attachments: [String])] = []
    private var droppedIDs: [String] = []
    private var imagesBackIDs: [String] = []

    /// The ids of the images its timeline shows.
    var imageIDs: [String] {
        items.flatMap { item -> [String] in
            switch item.kind {
            case .user(_, _, let attachments): attachments.map(\.id)
            case .tool(let tool): tool.image.map { [$0.id] } ?? []
            default: []
            }
        }
    }

    struct Reply: Equatable {
        var id: String
        var markdown: String
    }
    /// The open approval, if any (only the latest can be answered).
    private(set) var approval: Event.ApprovalRequest?
    /// How recent approvals were resolved, by number (a later `approval.resolved` for the
    /// same request, `expired`, replaces the first).
    private(set) var resolutions: [Int64: Decision] = [:]
    /// Between a welcome and its `caught_up`. The welcome says only whether an approval is
    /// open, not which: one kept from before may have been answered and replaced meanwhile,
    /// so until the replay is over it shows but can't be answered.
    private(set) var catchingUp = false
    /// The last event applied: the resume cursor.
    private(set) var lastSeq: Int64 = 0
    /// Unsent text in the composer.
    var draft = ""
    /// The time of the newest event, for sorting.
    private(set) var lastActivity: Date = .distantPast
    /// The Mac no longer lists it: only a live `session.updated` (or a welcome listing it
    /// again) brings its controls back.
    private var gone = false
    /// The latest assistant line, for the session list.
    private(set) var lastLine: String?
    /// The latest instruction's first line, whoever sent it: names a session that has no title.
    private(set) var lastPrompt: String?
    /// Its conversation's title, as the Mac last listed it among the past ones
    /// (`HostConnection.history`).
    var conversationTitle: String?

    init(summary: SessionSummary) {
        id = summary.id
        self.summary = summary
    }

    /// A welcome listed the session: its summary is the current state. An approval kept
    /// from before is dropped unless one is still open; the replay brings the open one.
    func welcomed(_ summary: SessionSummary) {
        self.summary = summary
        gone = false
        catchingUp = true
        side.catchingUp()
        if summary.turn != .awaitingApproval { approval = nil }
        noteTurnSeen()
    }

    /// A turn that runs with no start known (its `turn.updated` is not in what this device
    /// got): timed from now.
    private func noteTurnSeen() {
        if summary.turn == .idle {
            turnSince = nil
        } else if turnSince == nil {
            turnSince = .now
        }
    }

    /// The replay after the welcome is over: what shows now is current.
    func caughtUp() {
        catchingUp = false
        // Some history may be gone, and with it what became of instructions shown as queued: the
        // latest are the ones the Mac still has.
        let queued = pending.filter(\.isQueued).map(\.commandID)
        let over = Set(queued.dropLast(summary.queue))
        pending.removeAll { over.contains($0.commandID) }
    }

    /// The open approval can be answered from here.
    var approvalActionable: Bool { approval != nil && !catchingUp }

    /// What the running turn is doing, for the row at the end of the timeline; nil while no
    /// turn runs.
    var activity: TurnActivity? {
        guard summary.status == .active, summary.rc else { return nil }
        switch summary.turn {
        case .awaitingApproval: return .approval
        case .stopping: return .stopping
        case .running: return working
        default: break
        }
        // What has it at the Mac runs the turn.
        return switch summary.launchMac?.state {
        case .waiting: .waitingAtMac
        case .busy: working
        default: nil
        }
    }

    /// The tool that runs, or thinking.
    private var working: TurnActivity {
        guard let tool = running.last else { return .thinking }
        let item = TimelineItem.Tool(id: tool.id, name: tool.name, summary: tool.summary, input: .null)
        return .tool(name: tool.name, about: item.about(under: summary.cwd), whole: item.about)
    }

    /// A turn runs, here or at the Mac.
    var turnRuns: Bool { summary.turn != .idle || summary.launchMac?.working == true }

    /// Since when that goes on: the turn's start, or at the Mac, since when it is so there.
    var activitySince: Date? { summary.turn == .idle ? summary.launchMac?.since : turnSince }

    /// The delivery an instruction's row shows.
    func delivery(of item: TimelineItem) -> Delivery? {
        item.commandID.flatMap { deliveries[$0] }
    }

    /// `request` is still the open approval, and can be answered: the same request (`n` and
    /// digest) as now, and caught up with the Mac since.
    func canAnswer(_ request: Event.ApprovalRequest) -> Bool {
        guard approvalActionable, let approval else { return false }
        return approval.n == request.n && approval.digest == request.digest
    }

    /// Its name as shown: the user's (`label`), else the agent's own title, else its
    /// conversation's title or its latest instruction, as far as the app has them, else the
    /// directory's name. A title that is only the directory's name (denrei for Mac 0.1.4 and
    /// older launched with it) counts as none.
    var title: String {
        if let label = summary.label, !label.isEmpty { return label }
        if let title = summary.title?.trimmingCharacters(in: .whitespacesAndNewlines), !title.isEmpty,
           !namesDirectory(title) { return title }
        return conversationTitle ?? lastPrompt ?? directory
    }

    /// The name of the directory it runs in; in a worktree an agent made, of the repository's.
    var directory: String { URL(fileURLWithPath: Self.home(of: summary.cwd).path).lastPathComponent }

    /// `title` is only the name of its directory, or of the repository its worktree is of.
    private func namesDirectory(_ title: String) -> Bool {
        if title == directory || title == URL(fileURLWithPath: summary.cwd).lastPathComponent { return true }
        guard let worktree = summary.cwd.range(of: "/.claude/worktrees/") else { return false }
        return title == URL(fileURLWithPath: String(summary.cwd[..<worktree.lowerBound])).lastPathComponent
    }

    /// The directory `cwd` stands for, and whether it is in a worktree an agent made. Claude Code
    /// makes one in the repository, under a made-up name: the same place in the repository then.
    /// Codex's is named after the repository already.
    static func home(of cwd: String) -> (path: String, worktree: Bool) {
        guard let made = cwd.range(of: "/.claude/worktrees/") else { return (cwd, cwd.contains("/.codex/worktrees/")) }
        let below = cwd[made.upperBound...].drop { $0 != "/" }
        return (String(cwd[..<made.lowerBound] + below), true)
    }

    /// The name Claude Code made up for the worktree `cwd` is in.
    static func worktreeName(of cwd: String) -> String? {
        cwd.range(of: "/.claude/worktrees/").map { String(cwd[$0.upperBound...].prefix { $0 != "/" }) }
    }

    /// The first line of an instruction, as a name: at most 80 characters of it.
    private static func name(of prompt: String, command: PromptCommand?, agent: Agent) -> String? {
        let text = command.map { (agent == .codex ? "$" : "/") + $0.name + ($0.args.isEmpty ? "" : " " + $0.args) } ?? prompt
        let line = text.split(whereSeparator: \.isNewline).lazy
            .map { $0.trimmingCharacters(in: .whitespaces) }.first { !$0.isEmpty }
        return line.map { $0.count > 80 ? $0.prefix(80) + "…" : $0 }
    }

    func noteGap(_ reason: String) {
        if reason == "reset" {
            // Another history: what was applied belongs to the old one.
            items.removeAll()
            approval = nil
            resolutions.removeAll()
            lastSeq = 0
            lastLine = nil
            lastPrompt = nil
            pending.removeAll()
            side.reset()
            turnGen = nil
            turnSince = nil
            turnStopped = false
            running = []
            // The welcome said whether a turn runs; the replay may not show its start.
            noteTurnSeen()
        }
        let text = reason == "reset"
            ? String(localized: "The Mac's history was reset.")
            : String(localized: "Earlier history is no longer available.")
        append(TimelineItem(id: "gap-\(UUID())", at: .now, kind: .notice(text: text, level: .info)))
    }

    /// The Mac no longer lists the session: nothing about it can be answered from here.
    func markClosed() {
        gone = true
        summary.status = .closed
        summary.rc = false
        summary.turn = .idle
        approval = nil
        pending.removeAll()
    }

    /// What the Mac answered to new settings: said here only when no notice of the Mac's says it
    /// (they were the same already, say).
    func settingsAnswered(_ message: MacText?) {
        guard let message, !["claude_settings_taken", "claude_settings_later", "next_turn"].contains(message.code) else { return }
        localNotice(message.userText)
    }

    func localNotice(_ text: String, level: NoticeLevel = .info) {
        append(TimelineItem(id: "local-\(UUID())", at: .now, kind: .notice(text: text, level: level)))
    }

    /// Nothing was said in it yet, as far as its history tells: there is no conversation to open.
    var unbegun: Bool {
        !items.isEmpty && !items.contains {
            if $0.id.hasPrefix("gap-") { return true }
            return switch $0.kind {
            case .user: !$0.id.hasPrefix("failed-")
            case .assistant, .tool: true
            default: false
            }
        }
    }

    /// The latest reply's Markdown (`/copy`): the last final reply, or the latest text of a
    /// turn that hasn't given one.
    var lastReply: String? {
        var latest: String?
        for item in items.reversed() {
            guard case let .assistant(markdown, final) = item.kind else { continue }
            if final { return markdown }
            if latest == nil { latest = markdown }
        }
        return latest
    }

    /// A built-in command (`session.command`) sent from here, until what came of it is known.
    struct SentCommand: Equatable {
        let id: String
        let name: String
        let args: String
        /// What the composer had for it.
        let written: String
        let at: Date
        var state = State.sent
        /// The composer as it was once `written` was back in it.
        var restored: String?

        enum State {
            /// Waiting for the Mac's answer.
            case sent
            /// The Mac answered that it runs it.
            case taken
            /// The answer didn't come: the Mac may have it.
            case lost
        }
    }
    private(set) var sentCommands: [SentCommand] = []

    /// Command `name` goes out with `args`, taken from the composer: the id to send it by. One
    /// whose answer never came may have reached the Mac, so the same command sent again a
    /// moment later has the same id: the Mac runs it once.
    func sending(command name: String, args: String, now: Date = .now) -> String {
        let written = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        draft = ""
        if let i = sentCommands.lastIndex(where: { $0.name == name && $0.args == args && $0.state == .lost }),
           now.timeIntervalSince(sentCommands[i].at) < 10 * 60 {
            sentCommands[i].state = .sent
            sentCommands[i].restored = nil
            return sentCommands[i].id
        }
        let command = SentCommand(id: UUIDv7.make(), name: name, args: args, written: written, at: now)
        sentCommands = Array((sentCommands + [command]).suffix(8))
        return command.id
    }

    /// The Mac runs command `id`.
    func commandTaken(_ id: String) {
        if let i = sentCommands.firstIndex(where: { $0.id == id }) { sentCommands[i].state = .taken }
    }

    /// Command `id` didn't go through: its words are back in the composer. `refused`: the Mac
    /// said no, so sent again it is another command.
    func commandFailed(_ id: String, refused: Bool) {
        // What came of it was seen already: only its answer was lost.
        guard let i = sentCommands.firstIndex(where: { $0.id == id }) else { return }
        let command = sentCommands[i]
        stopRunning(command.name, id)
        if refused { sentCommands.remove(at: i) } else { sentCommands[i].state = .lost }
        giveBack(command)
    }

    /// Its words go back into the composer: beside what was written since, only when there is
    /// more to them than the command's name.
    private func giveBack(_ command: SentCommand) {
        let now = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        if now.isEmpty {
            draft = command.written
        } else if !command.args.isEmpty, !now.contains(command.written) {
            draft = draft.appending(dictation: command.written)
        } else {
            return
        }
        if let i = sentCommands.firstIndex(where: { $0.id == command.id }) { sentCommands[i].restored = draft }
    }

    /// What came of a command, by its id or its name: it is over. Words that went back into the
    /// composer, as its answer was lost, go again, unless something was written since.
    @discardableResult
    private func commandOver(id: String? = nil, name: String) -> SentCommand? {
        guard let i = sentCommands.firstIndex(where: { id == nil ? $0.name == name : $0.id == id }) else { return nil }
        let command = sentCommands.remove(at: i)
        if command.state == .lost, draft == command.restored, draft.hasSuffix(command.written) {
            draft = draft.dropLast(command.written.count).trimmingCharacters(in: .whitespacesAndNewlines)
        }
        return command
    }

    /// The line of command `name` goes: `command`'s, or without its id (an older Mac), any of that
    /// name.
    private func stopRunning(_ name: String, _ command: String?) {
        items.removeAll { command.map { "running-\(name)-\($0)" } == $0.id || command == nil && $0.id.hasPrefix("running-\(name)-") }
    }

    /// The line that says command `name` (`/context`, `/usage`), sent as `command`, runs, until what it says
    /// comes, or it fails.
    func runningNotice(_ name: String, _ command: String) {
        append(TimelineItem(id: "running-\(name)-\(command)", at: .now, kind: .notice(text: String(localized: "Running \("/" + name)"), level: .info)))
    }

    /// Applies one event; events at or below the cursor were applied already. History (the
    /// replay before `caught_up`) adds to the timeline; only `live` events change the
    /// session's state, which the welcome gave.
    func apply(_ event: Event, live: Bool) {
        guard event.seq > lastSeq else { return }
        lastSeq = event.seq
        let at = Date(timeIntervalSince1970: TimeInterval(event.at) / 1000)
        lastActivity = max(lastActivity, at)
        let id = String(event.seq)
        switch event.body {
        case .sessionUpdated(let s):
            // Changed after the welcome, or resumed.
            if live {
                summary = s
                gone = false
                noteTurnSeen()
            }
        case let .sessionConnected(by, _, _, _):
            append(TimelineItem(id: id, at: at, kind: .notice(text: Self.started(by, again: !items.isEmpty), level: .info)))
        case let .sessionDisconnected(by, reason):
            append(TimelineItem(id: id, at: at, kind: .notice(text: Self.ended(by, reason), level: .info)))
            approval = nil
        case let .messageUser(origin, _, commandID, written, attachments):
            // The ChatGPT app ends some with a line break, which would show as an empty line.
            let text = written.trimmingCharacters(in: .newlines)
            append(TimelineItem(id: id, at: at, kind: .user(text: text, origin: origin, attachments: attachments),
                                commandID: commandID, command: event.command))
            if let name = Self.name(of: text, command: event.command, agent: summary.agent) { lastPrompt = name }
            // Its `prompt.state` came just before it, and says how far it got.
            if let commandID {
                pending.removeAll { $0.commandID == commandID }
                promptSeen(commandID, gone: true)
            }
        case let .messageAssistant(final, markdown, named):
            let files = ReplyFiles(session: self.id, seq: event.seq, files: named)
            // The latest row that isn't a notice.
            let last = items.lastIndex { if case .notice = $0.kind { false } else { true } }
            if final, let last, case .assistant(let shown, false) = items[last].kind,
               shown.trimmingCharacters(in: .whitespacesAndNewlines) == markdown.trimmingCharacters(in: .whitespacesAndNewlines) {
                // Read from the transcript before Stop brought it as the reply: shown once.
                items[last].kind = .assistant(markdown: markdown, final: true)
                items[last].files = files
            } else {
                append(TimelineItem(id: id, at: at, kind: .assistant(markdown: markdown, final: final), files: files))
            }
            if live, final { latestReply = Reply(id: id, markdown: markdown) }
            if let line = markdown.split(separator: "\n").last(where: { !$0.trimmingCharacters(in: .whitespaces).isEmpty }) {
                lastLine = String(line)
            }
        case .toolStarted(let t):
            let tool = TimelineItem.Tool(id: t.toolUseID, name: t.name, summary: t.summary, input: t.input,
                                         diff: t.diff, diffDetail: t.diffDetail, ok: nil, excerpt: nil)
            append(TimelineItem(id: id, at: at, kind: .tool(tool)))
            if t.toolUseID != nil { running.removeAll { $0.id == t.toolUseID } }
            running.append((t.toolUseID, t.name, t.summary))
            if running.count > 16 { running.removeFirst() }
        case let .toolFinished(toolUseID, ok, excerpt, image):
            // That tool use, or without an id the latest one.
            if let i = running.lastIndex(where: { toolUseID == nil || $0.id == toolUseID }) { running.remove(at: i) }
            // The latest running row of that tool use (or the latest running row at all).
            if let index = items.lastIndex(where: {
                guard case .tool(let t) = $0.kind, t.ok == nil, !t.untold else { return false }
                return t.id == toolUseID
            }), case .tool(var t) = items[index].kind {
                t.ok = event.lost ? nil : ok
                t.untold = event.lost
                t.excerpt = excerpt
                t.image = image
                items[index].kind = .tool(t)
            } else if let image {
                // Its start isn't in the timeline: the image still shows.
                append(TimelineItem(id: id, at: at, kind: .tool(TimelineItem.Tool(
                    id: toolUseID, name: String(localized: "Image"), summary: "", input: .null, ok: ok, excerpt: excerpt,
                    image: image))))
            }
        case .approvalRequested(let a):
            // From history, only while the welcome said an approval is open: the latest
            // request not resolved later in the replay is that one.
            if live || summary.turn == .awaitingApproval {
                approval = a
            }
        case let .approvalResolved(n, decision, _):
            if let asked = approval, asked.n == n {
                approval = nil
                // A tool denied never runs, and no tool.finished comes for it.
                if decision == .deny, let i = running.lastIndex(where: { $0.name == asked.tool }) {
                    let denied = running.remove(at: i)
                    // Nor does its card go on showing it running.
                    if let index = items.lastIndex(where: {
                        guard case .tool(let t) = $0.kind, t.ok == nil else { return false }
                        return t.id == denied.id && t.name == denied.name
                    }), case .tool(var t) = items[index].kind {
                        t.ok = false
                        t.denied = true
                        items[index].kind = .tool(t)
                    }
                }
            }
            resolutions[n] = decision
            if resolutions.count > 64, let oldest = resolutions.keys.min() { resolutions[oldest] = nil }
            append(TimelineItem(id: id, at: at,
                                kind: .notice(text: Self.describe(decision), level: .info)))
        case let .turnUpdated(state, generation, _):
            if live {
                summary.turn = state
                summary.turnGen = generation
                // The summary that follows says whether it is one.
                summary.aside = false
            }
            if state == .running { turnStopped = false }
            if state == .idle {
                turnGen = nil
                turnSince = nil
                running = []
            } else {
                if generation != turnGen {
                    // A new turn: the last one's tools aren't running (its idle may be missed).
                    if turnGen != nil { running = [] }
                    turnGen = generation
                    turnSince = at
                }
            }
        case let .promptState(commandID, state, reason, position):
            // `/compact`, which waited for its turn like an instruction, and never ran.
            if state == .discarded || state == .rejected,
               let command = commandOver(id: commandID, name: "compact") { giveBack(command) }
            // Only when its words are known here. Else (sent by another device, or before the app was
            // started again) its row stays, with its words and how many images it had.
            let cancelled = state == .discarded && reason?.code == "cancelled"
            if cancelled { self.cancelled(commandID) }
            let sent = handed.firstIndex { $0.id == commandID }
            let back = sent != nil && comesBack(commandID, state, reason)
            if back, let i = sent {
                // Nothing reached the agent: the words go back into the composer, once (still
                // there when this comes before the result).
                let text = handed.remove(at: i).text
                droppedIDs = Array((droppedIDs + [commandID]).suffix(32))
                if !text.isEmpty, draft.trimmingCharacters(in: .whitespacesAndNewlines) != text {
                    draft = draft.appending(dictation: text)
                }
            }
            // Sent by another device, or before the app was started again: it shows like this
            // device's own, on its way.
            if state == .queued, let queued = event.queued, !refusedIDs.contains(commandID),
               !pending.contains(where: { $0.commandID == commandID }),
               !items.contains(where: { $0.commandID == commandID }) {
                pending.append(PendingPrompt(commandID: commandID, text: queued.text, images: queued.images,
                                             delivery: .queued(position: position), command: event.command,
                                             partial: queued.partial))
            }
            // The instruction's row shows how far it got; a notice says so only for one not
            // shown, and for one whose words went back into the composer.
            let shown = pending.contains { $0.commandID == commandID }
                || items.contains { $0.commandID == commandID }
            var kept = false
            if let delivery = Delivery(state, position: position) {
                // A Claude Code process the Mac's denrei runs: `sent` is only its input still to
                // be written, and `delivered` follows (docs/spec/05-protocol.md#promptstate).
                noteDelivery(commandID, delivery == .sent && summary.agent == .claude ? .sending : delivery)
                if let i = pending.firstIndex(where: { $0.commandID == commandID }) {
                    // Handed to the agent (its own row comes next), or dropped: no longer on its way.
                    if [.notDelivered, .sent, .delivered].contains(delivery) {
                        let prompt = pending.remove(at: i)
                        if delivery == .notDelivered, !back, !cancelled, !refusedIDs.contains(commandID) {
                            // Refused or discarded: its row stays where it was sent, with why.
                            noteFailure(commandID, FailedPrompt(
                                reason: reason.map(Self.why), count: prompt.failures + 1, images: prompt.images,
                                partial: prompt.partial))
                            append(TimelineItem(id: "failed-\(commandID)", at: at,
                                                kind: .user(text: prompt.text, origin: .device), commandID: commandID,
                                                command: prompt.command))
                            kept = true
                        }
                    } else {
                        pending[i].delivery = delivery
                    }
                }
            }
            // Not delivered, its words stay in the composer unless its row has them.
            promptSeen(commandID, gone: !back && (kept || state != .discarded && state != .rejected))
            // `sent` and `delivered` come right before the instruction's own row.
            let quiet = kept || refusedIDs.contains(commandID) || state == .sent || state == .delivered
                || (shown && (state == .queued || state == .unknown || cancelled))
                || (back && state == .discarded)
            if !quiet, let text = Self.describe(state, reason: reason, position: position) {
                append(TimelineItem(id: id, at: at, kind: .notice(text: text, level: state == .rejected ? .warn : .info)))
            }
        case let .notice(level, code, text, _, command):
            if code == "turn.stopped" { turnStopped = true }
            // Settings changed a few times in a row are said once: the composer shows what they are.
            if code == "launch.settings_changed", let last = items.last, case .notice(let said, _) = last.kind,
               said == text.userText { items.removeLast() }
            // A command that failed says so itself.
            if code == "command.failed" {
                if case .object(let d)? = text.detail, case .string(let name)? = d["name"] {
                    stopRunning(name, command)
                    // What it was to do is there to send again.
                    if let command = commandOver(id: command, name: name) { giveBack(command) }
                } else {
                    items.removeAll { $0.id.hasPrefix("running-") }
                }
            }
            // It may be another device's: one whose answer was lost stays, to be sent again as the same.
            if code == "command.compacted" { sentCommands.removeAll { $0.name == "compact" && $0.state == .taken } }
            // A failed stop of its launch is kept by HostConnection (`stopFailures`).
            append(TimelineItem(id: id, at: at, kind: .notice(text: text.userText, level: level)))
            if let code = text.code, NoticeCard.codes.contains(code), let detail = text.detail {
                noticeDetails[id] = detail
                if noticeDetails.count > 64, let oldest = noticeDetails.keys.min(by: { (Int64($0) ?? 0) < (Int64($1) ?? 0) }) {
                    noticeDetails[oldest] = nil
                }
            }
        case .commandOutput(let output):
            stopRunning(output.name, output.commandID)
            commandOver(id: output.commandID, name: output.name)
            let title = output.name == "btw" ? output.args : nil
            append(TimelineItem(id: id, at: at, kind: .output(
                name: output.name, markdown: output.text, title: title, format: output.format)))
        case .sideUpdated(let update):
            side.apply(update, live: live)
        case .unknown, .launchUpdated:
            // Host-wide: HostConnection keeps launches.
            break
        }
        if gone {
            summary.status = .closed
            summary.rc = false
            summary.turn = .idle
            approval = nil
        }
    }

    private func noteFailure(_ commandID: String, _ failure: FailedPrompt) {
        if failures.updateValue(failure, forKey: commandID) == nil { failureOrder.append(commandID) }
        if failureOrder.count > 64 { failures[failureOrder.removeFirst()] = nil }
    }

    private var failureOrder: [String] = []

    private func noteDelivery(_ commandID: String, _ delivery: Delivery) {
        if deliveries.updateValue(delivery, forKey: commandID) == nil { deliveryOrder.append(commandID) }
        if deliveryOrder.count > 64 { deliveries[deliveryOrder.removeFirst()] = nil }
    }

    private func append(_ item: TimelineItem) {
        items.append(item)
        // The timeline keeps the latest rows; older ones are on the Mac.
        if items.count > 2000 { items.removeFirst(items.count - 2000) }
    }

    /// The session can be used from devices (`session.connected`): started, or with a
    /// timeline already, resumed.
    static func started(_ by: Origin, again: Bool) -> String {
        switch (by == .device, again) {
        case (true, false): String(localized: "Session started from a device")
        case (true, true): String(localized: "Session resumed from a device")
        case (false, false): String(localized: "Session started at the Mac")
        case (false, true): String(localized: "Session resumed at the Mac")
        }
    }

    /// The session can't be used from devices any more (`session.disconnected`): ended, with
    /// why when that says more.
    static func ended(_ by: Origin, _ reason: MacText) -> String {
        if reason.code == "ended_from", case .object(let d)? = reason.detail, case .string(let device)? = d["device"] {
            return String(localized: "Session ended from \(device)")
        }
        guard plainEnds.contains(reason.code ?? "") || reason.english.isEmpty else {
            return String(localized: "Session ended: \(reason.userText)")
        }
        return by == .device
            ? String(localized: "Session ended from a device") : String(localized: "Session ended at the Mac")
    }

    /// Reasons that say no more than that it ended, and where. Those that say remote control
    /// was turned off come from denrei for Mac 0.1.4 and older.
    private static let plainEnds: Set<String> = [
        "ended_at_mac", "session_ended", "turned_off_at_pc", "turned_off_from_device", "turned_off_daemon_off",
    ]

    /// Why an instruction wasn't delivered. One discarded as remote control went off
    /// (`rc_turned_off`) was as the session ended, and says so.
    static func why(_ reason: MacText) -> String {
        guard reason.code == "rc_turned_off", case .object(let d)? = reason.detail else { return reason.userText }
        if let inner = d["reason"], case let inner = MacText("", detail: inner), let code = inner.code,
           !plainEnds.contains(code), let text = inner.localized {
            return text
        }
        return MacText("the session ended", detail: .object(["code": .string("session_ended")])).userText
    }

    static func describe(_ decision: Decision) -> String {
        switch decision {
        case .allow: String(localized: "Allowed")
        case .allowSession: String(localized: "Allowed for this session")
        case .deny: String(localized: "Denied")
        case .expired: String(localized: "The approval expired")
        case .pc: String(localized: "Answered at the Mac")
        case .handedBack: String(localized: "Handed back to the Mac")
        default: decision.rawValue
        }
    }

    static func describe(_ state: PromptState, reason: MacText?, position: Int?) -> String? {
        switch state {
        case .queued:
            position.map { String(localized: "Queued (position \($0))") } ?? String(localized: "Queued")
        case .sent:
            String(localized: "Sent to Codex")
        case .delivered:
            nil  // the message itself appears
        case .discarded:
            reason.map { String(localized: "Discarded: \(why($0))") } ?? String(localized: "Discarded")
        case .rejected where reason?.code == "attachment_gone":
            String(localized: "Not sent: an image was no longer kept on the Mac, so nothing reached the agent.")
        case .rejected:
            reason.map { String(localized: "Not sent: \(why($0))") } ?? String(localized: "Not sent")
        default:
            String(localized: "May not have arrived")
        }
    }
}

extension SessionSummary {
    /// The section of the session list.
    var section: SessionSection {
        // Closed, or not used from devices any more (`rc` off).
        if status == .closed || !rc { return .ended }
        if turn == .awaitingApproval { return .needsYou }
        if turn == .running || turn == .stopping { return .running }
        // A turn of what has it at the Mac, which isn't the session's.
        switch launchMac?.state {
        case .waiting: return .needsYou
        case .busy: return .running
        default: return .idle
        }
    }
}

enum SessionSection: Int, CaseIterable, Identifiable {
    case needsYou, running, idle, ended
    var id: Int { rawValue }

    var title: String {
        switch self {
        case .needsYou: String(localized: "Needs You")
        case .running: String(localized: "Running")
        case .idle: String(localized: "Idle")
        case .ended: String(localized: "Ended")
        }
    }
}

extension SessionModel: Hashable {
    nonisolated static func == (a: SessionModel, b: SessionModel) -> Bool { a === b }
    nonisolated func hash(into hasher: inout Hasher) { hasher.combine(ObjectIdentifier(self)) }
}
