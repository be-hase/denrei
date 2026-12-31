import DenreiKit
import Foundation

/// Send Again asked for an instruction's row: the composer sends its text.
struct ResendRequest: Equatable, Identifiable {
    let id = UUID()
    var commandID: String
    var text: String
    var command: PromptCommand? = nil
}

/// An instruction as it goes to the Mac. Sent again unchanged, it keeps its command, so it runs once.
struct PromptAttempt: Equatable, Decodable {
    var text: String
    var attachments: [String]
    /// The slash command it runs (`prompt.send` `command`).
    var command: PromptCommand?
    var commandID: String
    fileprivate var sent: Int64
    var sentAt: Date { Date(milliseconds: sent) }

    private enum CodingKeys: String, CodingKey { case text, attachments, command, commandID = "command_id", sent = "sent_at" }
}

/// What the composer's text is sent as.
struct Instruction: Decodable {
    let text: String
    let command: PromptCommand?
}

/// What the app shows of one session. What the Mac says and what the user does go to the core in
/// Rust, which has the rules (`daemon/crates/denrei-app`); this is what it answered, for the screens.
@MainActor
@Observable
final class SessionModel: Identifiable {
    let id: String
    /// The Mac it is of, which has the core.
    /// A screen that still shows the session of a Mac just forgotten has it too: `HostConnection.forgotten`
    /// lets go of the sessions then.
    @ObservationIgnored let host: HostConnection
    private(set) var summary: SessionSummary
    private(set) var section = SessionSection.idle

    /// When it was last active, for its place in a list. One that runs is active now: by the time
    /// of what it did last, several that run would change places with everything they do.
    var placedAt: Date { section == .running ? .distantFuture : lastActivity }

    /// What a launched session runs with, chosen or not; nothing while its conversation is open at
    /// the Mac, which has settings of its own.
    private(set) var runs = LaunchSettings()
    /// The model the last reply came from, or it runs with. Nil until the agent says, and from a Mac
    /// that doesn't.
    private(set) var replying: String?
    /// What a device may do with it, and is told of that.
    private(set) var may = May()

    private var rows = Rows()
    var items: [TimelineItem] { rows.items }
    /// The latest final reply that came live (not from history): read aloud when that is on.
    private(set) var latestReply: Reply?
    /// The images of the instruction being written.
    let images = ImageDraft()
    /// What was asked beside the conversation.
    @ObservationIgnored private(set) lazy var side = SideChat(of: self)

    /// The name being written for it when the lock closed Rename.
    @ObservationIgnored private var nameWritten: String?

    /// Rename opens with this: its title, or what the lock closed it on.
    func nameToEdit() -> String {
        defer { nameWritten = nil }
        return nameWritten ?? title
    }

    /// The lock closes Rename.
    func keep(name: String) { nameWritten = name }

    /// Named otherwise: with `/rename` and what follows it.
    func forgetName() { nameWritten = nil }

    /// The latest turn was stopped, and none has begun since.
    private(set) var turnStopped = false
    /// Instructions not yet delivered, the latest last.
    private(set) var pending: [PendingPrompt] = []
    /// Sent or about to be, with no answer yet: any may have reached the Mac.
    private(set) var unansweredPrompts: [PromptAttempt] = []
    /// Send Again asked for, until the composer takes it.
    var resendRequest: ResendRequest?
    private var dropped: Set<String> = []

    /// The open approval, if any (only the latest can be answered).
    private(set) var approval: ApprovalRequest?
    /// How recent approvals were resolved, by number (a later `approval.resolved` for the
    /// same request, `expired`, replaces the first).
    private(set) var resolutions: [Int64: Decision] = [:]
    /// Between a welcome and its `caught_up`. The welcome says only whether an approval is
    /// open, not which: one kept from before may have been answered and replaced meanwhile,
    /// so until the replay is over it shows but can't be answered.
    private(set) var catchingUp = false

    private var written = ""
    /// Unsent text in the composer.
    var draft: String {
        get { written }
        set { if newValue != written { does(CoreCall("write", ["text": newValue])) } }
    }
    /// The last event applied: the resume cursor.
    private(set) var lastSeq: Int64 = 0
    /// The time of the newest event, for sorting.
    private(set) var lastActivity: Date = .distantPast
    /// The latest assistant line, for the session list.
    private(set) var lastLine: String?

    /// The slash commands it offers, the app's own among them.
    private(set) var commands: [SlashCommand] = []
    /// Any of the session's own is known.
    private(set) var commandsKnown = false
    private(set) var commandsState = CommandsState.notLoaded
    private var typedAs: TypedCommand.Given?
    /// What the draft says of commands; nil while it begins as none does.
    var typed: TypedCommand? { typedAs.map { TypedCommand($0, among: commands) } }
    /// What its composer says, and whether it takes something.
    private(set) var composer = ComposerShown()

    /// Its name as shown: the user's (`label`), else the agent's own title, else its conversation's
    /// or its latest instruction, as far as the app has them, else the directory's name.
    private(set) var title = ""
    /// The name of the directory it runs in; in a worktree an agent made, of the repository's.
    private(set) var directory = ""

    // The turn

    /// What the running turn is doing, for the row at the end of the timeline; nil while no
    /// turn runs.
    private(set) var activity: TurnActivity?
    /// Since when that goes on, by the Mac's clock, or when this device first saw it run.
    private(set) var activitySince: Date?
    /// A turn runs, here or at the Mac.
    private(set) var turnRuns = false
    /// The timeline ends with the row of the tool running: what `activity` says is on screen just above.
    private(set) var toolShownLast = false
    /// A turn runs that Stop ends.
    private(set) var stoppable = false
    /// The turn that runs was started in a terminal at the Mac (Codex): Stop ends it there, so
    /// it asks first.
    private(set) var stopsAtMac = false
    private var stopGen: Int64?
    /// Stop, for the turn shown now: one that begins before it gets there isn't stopped.
    var stop: Command.Op { .turnStop(session: id, gen: stopGen) }

    /// The Mac can take an instruction out of its queue (`Welcome.Host.promptCancel`).
    private(set) var cancelsPrompts = false
    /// The instructions Cancel was tapped for, while the Mac hasn't answered.
    private(set) var cancelling: Set<String> = []

    /// What runs beside the turn, or is scheduled, as its summary names it.
    private(set) var tasks: [SessionTask] = []

    /// Continue in a Copy, as far as it is (docs/spec/07-ios-app.md#going-on-in-a-copy).
    private var copy = Copy()

    struct Reply: Equatable {
        var id: String
        var markdown: String
    }

    init(summary: SessionSummary, host: HostConnection) {
        id = summary.id
        self.summary = summary
        self.host = host
    }

    /// Has the core do `what`, and shows what changed. Its answer.
    func did<Answer: Decodable>(_ what: CoreCall) -> Answer? { host.did(id, what) }

    /// What follows the slash command of `written` in the composer, or nil if it isn't there any more.
    func follows(_ written: String) -> String? {
        guard let command = written.split(whereSeparator: \.isWhitespace).first else { return nil }
        let now = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard now.hasPrefix(command) else { return nil }
        let rest = now.dropFirst(command.count)
        return rest.first?.isWhitespace ?? true ? rest.trimmingCharacters(in: .whitespacesAndNewlines) : nil
    }

    func does(_ what: CoreCall) { let _: Nothing? = host.did(id, what) }

    // The approval

    /// The open approval can be answered from here.
    var approvalActionable: Bool { approval != nil && !catchingUp }

    /// `request` is still the open approval, and can be answered: the same request (`n` and
    /// digest) as now, and caught up with the Mac since.
    func canAnswer(_ request: ApprovalRequest) -> Bool {
        guard approvalActionable, let approval else { return false }
        return approval.n == request.n && approval.digest == request.digest
    }

    /// Approval `n` was answered, here or elsewhere.
    func resolved(_ n: Int64, _ decision: Decision) {
        resolutions[n] = decision
        if resolutions.count > 64, let oldest = resolutions.keys.min() { resolutions[oldest] = nil }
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

    // Instructions

    /// What the composer has, as it is sent.
    func instruction() -> Instruction { did(CoreCall("instruction")) ?? Instruction(text: draft, command: nil) }

    func cancelBegan(_ commandID: String) { does(CoreCall("cancel_began", ["id": commandID])) }
    func cancelAnswered(_ commandID: String) { does(CoreCall("cancel_answered", ["id": commandID])) }

    /// The Mac dropped the instruction (its words went back into the composer).
    func dropped(_ commandID: String) -> Bool { dropped.contains(commandID) }

    /// Send Again on the row of a refused instruction: possible for one without images.
    func requestResend(_ item: TimelineItem) {
        guard let commandID = item.commandID, case .user(let text, _, _) = item.kind, item.failure?.resendable == true
        else { return }
        resendRequest = ResendRequest(commandID: commandID, text: text, command: item.command)
    }

    /// The command for this instruction: the unanswered one if it is the same, else a new one.
    func promptAttempt(text: String, attachments: [String], command: PromptCommand? = nil) -> PromptAttempt? {
        did(CoreCall("attempt", ["text": text, "attachments": attachments, "command": command]))
    }

    /// Handed to the channel: until it is delivered, it shows at the end of the timeline.
    func promptHanded(_ attempt: PromptAttempt, draft: String? = nil) {
        does(CoreCall("handed_over", [
            "id": attempt.commandID, "text": attempt.text, "attachments": attempt.attachments, "command": attempt.command,
            "draft": draft ?? attempt.text,
        ]))
    }

    /// Answered (or never handed to the channel): a new instruction from now on.
    func promptSettled(_ attempt: PromptAttempt) { does(CoreCall("settled", ["id": attempt.commandID])) }

    // Slash commands

    /// Whether the Mac is to be asked for them, which goes out then. `old`: only if there are none,
    /// or they are old.
    func loadsCommands(old: Bool) -> Bool { did(CoreCall("load_commands", ["old": old])) ?? false }
    func commandsListed(_ data: JSONValue?) { does(CoreCall("commands_listed", ["data": resultData(data)])) }
    /// The Mac is too old to list them.
    func commandsUnsupported() { does(CoreCall("commands_unsupported")) }
    func commandsFailed(_ why: Said) { does(CoreCall("commands_failed", ["why": why])) }

    /// Command `name` goes out with `args`, taken from the composer: the id to send it by. One
    /// whose answer never came may have reached the Mac, so the same command sent again a
    /// moment later has the same id: the Mac runs it once.
    func sending(command name: String, args: String) -> String {
        did(CoreCall("sending", ["name": name, "args": args])) ?? UUIDv7.make()
    }

    /// The Mac runs command `id`.
    func commandTaken(_ id: String) { does(CoreCall("command_taken", ["id": id])) }

    /// Command `id` didn't go through: its words are back in the composer. `refused`: the Mac
    /// said no, so sent again it is another command.
    func commandFailed(_ id: String, refused: Bool) { does(CoreCall("command_failed", ["id": id, "refused": refused])) }

    /// The line that says command `name` (`/context`, `/usage`), sent as `command`, runs, until what
    /// it says comes, or it fails.
    func runningNotice(_ name: String, _ command: String) { does(CoreCall("running_notice", ["name": name, "id": command])) }

    // The timeline

    /// How its rows are laid out.
    var entries: [TimelineEntry] {
        // Read also when they are the ones laid out before, so that a change is seen.
        let rows = rows
        if let shown, shown.version == rows.version { return shown.entries }
        let entries = Laid.entries(rows.laid, rows.items[...])
        shown = (rows.version, entries)
        return entries
    }
    @ObservationIgnored private var shown: (version: Int, entries: [TimelineEntry])?

    /// The tool calls whose details show, and the folds that are open: the calls don't fold away
    /// from under the reader.
    func opens(_ ids: Set<String>) { does(CoreCall("opens", ["ids": Array(ids)])) }

    /// Something the app itself says there.
    func localNotice(_ text: String, level: NoticeLevel = .info) {
        does(CoreCall("notice", ["text": text, "level": level.rawValue]))
    }

    /// What the Mac answered to new settings: said here only when no notice of the Mac's says it
    /// (they were the same already, say).
    func settingsAnswered(_ message: MacText?) {
        guard let message, !["claude_settings_taken", "claude_settings_later", "next_turn"].contains(message.code) else { return }
        localNotice(message.userText)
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

    // Where it is

    /// The directory `cwd` stands for, and whether it is in a worktree an agent made. Claude Code
    /// makes one in the repository, under a made-up name: the same place in the repository then.
    /// Codex's is named after the repository already.
    static func home(of cwd: String) -> (path: String, worktree: Bool) {
        guard let made = cwd.range(of: "/.claude/worktrees/") else { return (cwd, cwd.contains("/.codex/worktrees/")) }
        let below = cwd[made.upperBound...].drop { $0 != "/" }
        return (String(cwd[..<made.lowerBound] + below), true)
    }

    // What the core says

    /// What changed in a session.
    struct Changes: Decodable {
        let s: String
        /// Of the fields: a session that isn't here yet is made of it.
        let summary: SessionSummary?
        fileprivate let set: CoreSet<SessionModel>?
        fileprivate let rows: [RowChange]
        fileprivate let layout: [Laid.Splice]
        fileprivate let images: Images?

        /// What becomes of the composer's images.
        fileprivate struct Images: Decodable {
            /// They were sent.
            var clear: [String]?
            /// These uploads of an instruction that was dropped are the composer's again.
            var put_back: [String]?
            /// These were written with a launch, or in New Session.
            var take: [String]?
            /// They are uploaded anew.
            var forget: Bool?
        }

        init(from decoder: any Decoder) throws {
            let o = try CoreObject(decoder)
            s = try o("s")
            let fields = try o.object("set")
            summary = try fields?.some("summary")
            set = try fields.map(CoreSet.init)
            rows = try o.list("rows")
            layout = try o.list("layout")
            images = try o.some("images")
        }
    }

    func take(_ changes: Changes) {
        if let summary = changes.summary { self.summary = summary }
        changes.set?.apply(to: self)
        if !changes.rows.isEmpty || !changes.layout.isEmpty { rows.take(changes, in: id) }
        guard let given = changes.images else { return }
        images.clear(given.clear ?? [])
        if given.forget == true { images.forgetUploads() }
        if let ids = given.put_back, !ids.isEmpty { images.putBack(ids, from: host.host.id) }
        images.take(host.launching.written(given.take ?? []), for: host)
    }

    /// Its rows, and how they are laid out. Both change in one: right as something of a model begins to
    /// change, SwiftUI may draw what waits to be drawn, which has to find the two in step.
    private struct Rows {
        var items: [TimelineItem] = []
        var laid: [Laid] = []
        /// Another one after each change.
        var version = 0

        /// The rows are the core's, at the same places.
        mutating func take(_ changes: Changes, in session: String) {
            version += 1
            for change in changes.rows {
                switch change {
                case .add(var row):
                    row.files?.session = session
                    items.append(row)
                case .set(let at, var row):
                    row.files?.session = session
                    items[at] = row
                case .tool(let at, let end): items[at].ended(end)
                case .fate(let at, let fate): items[at].fared(fate)
                case .remove(let at): items.remove(at: at)
                case .drop(let count): items.removeFirst(count)
                }
            }
            for splice in changes.layout { laid.replaceSubrange(splice.at..<splice.at + splice.gone, with: splice.then) }
        }
    }
}

extension SessionModel: CoreMirror {
    static func setter(_ name: CoreObject.Name, _ fields: CoreObject) throws -> Setter? {
        switch name.stringValue {
        // Read by the changes, and set with them.
        case "summary": { _ in }
        case "section": try set(\.section, name, fields)
        case "may": try set(\.may, name, fields)
        case "runs": try { let runs = LaunchSettings(json: try fields(name)); return { $0.runs = runs } }()
        case "replying": try set(\.replying, name, fields)
        case "title": try { let title: SessionTitle? = try fields(name); return { $0.title = title?.shown ?? "" } }()
        case "directory": try set(\.directory, name, fields)
        case "activity": try set(\.activity, name, fields)
        case "activity_since": try { let since = try fields.time(name); return { $0.activitySince = since } }()
        case "tool_shown_last": try set(\.toolShownLast, name, fields)
        case "turn_runs": try set(\.turnRuns, name, fields)
        case "turn_stopped": try set(\.turnStopped, name, fields)
        case "stoppable": try set(\.stoppable, name, fields)
        case "stops_at_mac": try set(\.stopsAtMac, name, fields)
        case "stop_gen": try set(\.stopGen, name, fields)
        case "catching_up": try set(\.catchingUp, name, fields)
        case "approval": try set(\.approval, name, fields)
        case "draft": try set(\.written, name, fields)
        case "pending": try set(\.pending, name, fields)
        case "unanswered": try set(\.unansweredPrompts, name, fields)
        case "cancels": try set(\.cancelsPrompts, name, fields)
        case "cancelling": try set(\.cancelling, name, fields)
        case "dropped": try set(\.dropped, name, fields)
        case "latest_reply": try {
            let said: [String]? = try fields(name)
            let reply = said.flatMap { $0.count == 2 ? Reply(id: $0[0], markdown: $0[1]) : nil }
            return { $0.latestReply = reply }
        }()
        case "last_line": try set(\.lastLine, name, fields)
        case "last_seq": try set(\.lastSeq, name, fields)
        case "last_activity": try { let at = try fields.time(name) ?? .distantPast; return { $0.lastActivity = at } }()
        case "copy": try set(\.copy, name, fields)
        case "commands": try set(\.commands, name, fields)
        case "commands_known": try set(\.commandsKnown, name, fields)
        case "commands_state": try set(\.commandsState, name, fields)
        case "typed": try set(\.typedAs, name, fields)
        case "composer": try set(\.composer, name, fields)
        case "tasks": try set(\.tasks, name, fields)
        default: try SideChat.setter(name, fields).map { set in { set($0.side) } }
        }
    }
}

/// What a session is called.
struct SessionTitle: Decodable {
    let text: String
    /// It is an instruction's line, of which at most 80 characters show.
    let long: Bool

    var shown: String { long && text.count > 80 ? text.prefix(80) + "…" : text }
}

// Going on in a copy (docs/spec/07-ios-app.md#going-on-in-a-copy)

extension SessionModel {
    fileprivate struct Copy: Decodable {
        var starting = false
        var opened: String?
        var error: Said?
    }

    /// A copy of the conversation asked for (`HostConnection.continueInCopy`), from when the
    /// request is handed to the channel.
    struct SentCopy: CoreJSON {
        var commandID: String
        /// The composer as it was sent with it, which stays until the copy is there.
        var draft: String
        var images: ImageDraft.Uploaded?

        var inJSON: JSONValue { CoreFields(["command": commandID, "draft": draft, "images": images?.own]).inJSON }
    }

    /// Continue in a Copy is under way: from the tap until the copy is there, or couldn't be made.
    var startingCopy: Bool { copy.starting }
    /// The launch of the copy that is there: its screen opens in place of this one's.
    var copiedTo: String? { copy.opened }
    /// Why the copy couldn't be made.
    var copyError: String? { copy.error?.text }

    func copyBegins() { does(CoreCall("copy_begin")) }

    /// The command to ask for it with: the same one again while it has no answer.
    func copyCommand(_ request: LaunchRequest) -> String { did(CoreCall("copy_command", ["request": request])) ?? UUIDv7.make() }

    func copySent(_ sent: SentCopy) { does(CoreCall("copy_sent", with: sent)) }

    /// The Mac makes the copy asked for with `launch`.
    func copyTaken(_ launch: String, _ sent: SentCopy) { does(CoreCall("copy_taken", ["launch": launch, "sent": sent])) }

    /// It didn't go through. `refused`: the Mac said no, `attachments` for its images. `why`: what the user is told.
    func copyFailed(refused: Bool, attachments: Bool, why: Said?) {
        does(CoreCall("copy_failed", ["refused": refused, "attachments": attachments, "why": why]))
    }

    func copyOpenedSeen() { does(CoreCall("copy_opened_seen")) }
    func copyErrorSeen() { does(CoreCall("copy_error_seen")) }
}

// Where its conversation is (docs/spec/07-ios-app.md#opening-it-at-the-mac)

extension SessionModel {
    /// Where the Mac's denrei says it is: nil for Codex, for a session not launched from a device,
    /// and from a Mac that doesn't say.
    var held: String? { summary.launchHeld }

    /// What has it at the Mac; nil when nothing does, and from a Mac that doesn't say.
    var atMac: AtMac? { summary.launchHeld == "mac" ? summary.launchMac : nil }

    /// The other Codex at the Mac that has its thread.
    var elsewhere: AtMac? { may.copy ? summary.launchMac : nil }
}

extension AtMac {
    /// What a list says of a conversation it has.
    static func label(_ mac: AtMac?) -> String {
        let said: Said? = SessionCore.ask(CoreCall("at_mac", ["place": mac?.place.rawValue, "state": mac?.state.rawValue, "app": mac?.app]))
        return said?.text ?? ""
    }
}

/// The project of a session: the directory its agent works in, as the core tells them apart.
struct SessionProject: Decodable {
    /// The same for the same directory on any Mac.
    let key: String
    let name: String

    /// The one of each of `sessions`.
    @MainActor static func of(_ sessions: [SessionModel]) -> [SessionProject] {
        let cwds = sessions.map(\.summary.cwd)
        return SessionCore.ask(CoreCall("projects", with: cwds)) ?? cwds.map { SessionProject(key: $0, name: $0) }
    }

    /// `sessions` by project: the project with the latest activity first, and in each the latest
    /// session.
    @MainActor static func grouped(_ sessions: [SessionModel]) -> [(project: SessionProject, sessions: [SessionModel])] {
        let all = sessions.sorted { ($0.placedAt, $1.id, $1.host.id) > ($1.placedAt, $0.id, $0.host.id) }
        var found: [(project: SessionProject, sessions: [SessionModel])] = []
        for (session, project) in zip(all, of(all)) {
            if let i = found.firstIndex(where: { $0.project.key == project.key }) {
                found[i].sessions.append(session)
            } else {
                found.append((project, [session]))
            }
        }
        return found
    }
}

enum SessionSection: String, CaseIterable, Identifiable, Decodable {
    case needsYou = "needs_you", running, idle, ended
    var id: String { rawValue }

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
