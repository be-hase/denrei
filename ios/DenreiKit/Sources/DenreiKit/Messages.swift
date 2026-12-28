import Foundation

// Application messages (docs/spec/05-protocol.md#application-messages). Each record carries
// one UTF-8 JSON object with a type `t`.
//
// Decoding is lenient so that a newer daemon doesn't break an older app: unknown fields are
// ignored, unknown message types and event kinds decode as `.unknown`, and a kind-specific
// field that is missing or has an unexpected type falls back to a default. Enumerations are
// open (`OpenEnum`), so unknown values are kept as they are.

/// A string enumeration that keeps values it doesn't know.
public protocol OpenEnum: RawRepresentable<String>, Codable, Hashable, Sendable, ExpressibleByStringLiteral,
    CustomStringConvertible
{
    init(rawValue: String)
}

extension OpenEnum {
    public init(stringLiteral value: String) { self.init(rawValue: value) }
    public init(from decoder: any Decoder) throws { self.init(rawValue: try String(from: decoder)) }
    public func encode(to encoder: any Encoder) throws { try rawValue.encode(to: encoder) }
    public var description: String { rawValue }
}

public struct Agent: OpenEnum {
    public let rawValue: String
    public init(rawValue: String) { self.rawValue = rawValue }
    public static let claude: Self = "claude"
    public static let codex: Self = "codex"
}

public struct Surface: OpenEnum {
    public let rawValue: String
    public init(rawValue: String) { self.rawValue = rawValue }
    public static let terminal: Self = "terminal"
    public static let desktop: Self = "desktop"
    public static let launched: Self = "launched"
}

/// Where a launch is (docs/spec/05-protocol.md#launching).
public struct LaunchState: OpenEnum {
    public let rawValue: String
    public init(rawValue: String) { self.rawValue = rawValue }
    /// The agent was started; its first prompt hasn't reached the daemon yet.
    public static let starting: Self = "starting"
    /// `session` names the new session.
    public static let bound: Self = "bound"
    public static let failed: Self = "failed"
    /// Ended from a device before it was bound.
    public static let cancelled: Self = "cancelled"
    /// Ended from a device after it was bound.
    public static let ended: Self = "ended"
}

/// A session started from a device: `launch.updated` events and `welcome.launches`.
public struct Launch: Decodable, Sendable, Equatable, Identifiable {
    /// The launch id.
    public var id: String
    public var agent: Agent
    public var path: String
    public var worktree: Bool
    public var state: LaunchState
    /// The name of the device that asked for it.
    public var device: String
    /// Once bound: the new session.
    public var session: String?
    /// Why it failed or was cancelled.
    public var reason: MacText?
    /// The command that continues the session at the PC.
    public var attachHint: String?
    /// The `command_id` of the `launch.start` that asked for it.
    public var commandID: String?
    /// What it was started with, or changed to since.
    public var settings: LaunchSettings

    public init(
        id: String, agent: Agent, path: String, worktree: Bool = false, state: LaunchState, device: String = "",
        session: String? = nil, reason: MacText? = nil, attachHint: String? = nil, commandID: String? = nil,
        settings: LaunchSettings = LaunchSettings()
    ) {
        self.id = id
        self.agent = agent
        self.path = path
        self.worktree = worktree
        self.state = state
        self.device = device
        self.session = session
        self.reason = reason
        self.attachHint = attachHint
        self.commandID = commandID
        self.settings = settings
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        id = try c.req("launch")
        agent = c.get("agent", "")
        path = c.get("path", "")
        worktree = c.get("worktree", false)
        state = c.get("state", "")
        device = c.get("device", "")
        session = c.opt("session")
        reason = (c.opt("reason") as String?).map { MacText($0, detail: c.opt("detail")) }
        attachHint = c.opt("attach_hint")
        commandID = c.opt("command_id")
        settings = LaunchSettings(json: c.opt("settings"))
    }

    /// Starting, or bound: it can still be ended.
    public var active: Bool { state == .starting || state == .bound }
}

/// A directory a launch can start in: one the agent was already used in.
public struct LaunchCandidate: Sendable, Equatable, Identifiable, Decodable {
    public var name: String
    public var path: String
    /// ms since the Unix epoch.
    public var lastUsed: Int64
    /// In a Git work tree: only then is Worktree offered.
    public var git: Bool

    public var id: String { path }

    public init(name: String, path: String, lastUsed: Int64, git: Bool) {
        self.name = name
        self.path = path
        self.lastUsed = lastUsed
        self.git = git
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        path = try c.req("path")
        name = c.get("name", URL(fileURLWithPath: path).lastPathComponent)
        lastUsed = c.get("last_used", 0)
        git = c.get("git", false)
    }
}

public struct SessionStatus: OpenEnum {
    public let rawValue: String
    public init(rawValue: String) { self.rawValue = rawValue }
    public static let active: Self = "active"
    public static let closed: Self = "closed"
}

public struct TurnState: OpenEnum {
    public let rawValue: String
    public init(rawValue: String) { self.rawValue = rawValue }
    public static let idle: Self = "idle"
    public static let running: Self = "running"
    public static let awaitingApproval: Self = "awaiting_approval"
    public static let stopping: Self = "stopping"
}

/// Where something came from: the PC or a device.
public struct Origin: OpenEnum {
    public let rawValue: String
    public init(rawValue: String) { self.rawValue = rawValue }
    public static let pc: Self = "pc"
    public static let device: Self = "device"
}

/// An answer to an approval request, and how one was resolved.
public struct Decision: OpenEnum {
    public let rawValue: String
    public init(rawValue: String) { self.rawValue = rawValue }
    public static let allow: Self = "allow"
    public static let allowSession: Self = "allow_session"
    public static let deny: Self = "deny"
    // Resolutions only.
    public static let expired: Self = "expired"
    public static let pc: Self = "pc"
    public static let handedBack: Self = "handed_back"
}

public struct NoticeLevel: OpenEnum {
    public let rawValue: String
    public init(rawValue: String) { self.rawValue = rawValue }
    public static let info: Self = "info"
    public static let warn: Self = "warn"
    public static let error: Self = "error"
}

/// Any JSON value, for fields whose shape is open (tool inputs, result data).
public enum JSONValue: Codable, Hashable, Sendable {
    case null
    case bool(Bool)
    /// A number with an integral value that fits in 64 bits, kept exact (a `Double` would
    /// round integers above 2^53).
    case integer(Int64)
    /// Any other number.
    case number(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])

    public init(from decoder: any Decoder) throws {
        let c = try decoder.singleValueContainer()
        if c.decodeNil() {
            self = .null
        // The most usual first: a guess that is wrong takes as long as several that are right.
        } else if let v = try? c.decode(String.self) {
            self = .string(v)
        } else if let v = try? c.decode(Bool.self) {
            self = .bool(v)
        } else if let v = try? c.decode([String: JSONValue].self) {
            self = .object(v)
        } else if let v = try? c.decode(Int64.self) {
            self = .integer(v)
        } else if let v = try? c.decode(Double.self) {
            self = .number(v)
        } else {
            self = .array(try c.decode([JSONValue].self))
        }
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.singleValueContainer()
        switch self {
        case .null: try c.encodeNil()
        case .bool(let v): try c.encode(v)
        case .integer(let v): try c.encode(v)
        case .number(let v): try c.encode(v)
        case .string(let v): try c.encode(v)
        case .array(let v): try c.encode(v)
        case .object(let v): try c.encode(v)
        }
    }
}

extension JSONValue {
    var text: String? {
        if case .string(let s) = self { return s }
        return nil
    }
}

/// A JSON key, for containers whose keys are spelled out where they are read.
struct JSONKey: CodingKey {
    let stringValue: String
    init(_ s: String) { stringValue = s }
    init(stringValue s: String) { stringValue = s }
    var intValue: Int? { nil }
    init?(intValue: Int) { nil }
}

extension KeyedDecodingContainer where K == JSONKey {
    /// A required field.
    func req<T: Decodable>(_ key: String) throws -> T { try decode(T.self, forKey: JSONKey(key)) }
    /// An optional field: absent, `null` or of an unexpected type reads as `nil`.
    func opt<T: Decodable>(_ key: String) -> T? { (try? decodeIfPresent(T.self, forKey: JSONKey(key))) ?? nil }
    /// A field with a default for absent, `null` or unexpected values.
    func get<T: Decodable>(_ key: String, _ fallback: T) -> T { opt(key) ?? fallback }
}

extension KeyedEncodingContainer where K == JSONKey {
    mutating func put(_ value: some Encodable, _ key: String) throws { try encode(value, forKey: JSONKey(key)) }
    mutating func put(_ value: (some Encodable)?, _ key: String) throws { try encodeIfPresent(value, forKey: JSONKey(key)) }
}

// MARK: - Device to daemon

/// The first message on every device channel.
public struct Hello: Encodable, Sendable {
    public struct App: Codable, Sendable {
        public var version: String
        public var build: Int?
        public init(version: String, build: Int? = nil) {
            self.version = version
            self.build = build
        }
    }

    /// The last event sequence numbers the device has, so the daemon sends only newer ones.
    public struct Resume: Codable, Sendable {
        /// Host-wide events (session id `""`).
        public var host: Int64?
        public var sessions: [String: Int64]
        public init(host: Int64? = nil, sessions: [String: Int64] = [:]) {
            self.host = host
            self.sessions = sessions
        }
    }

    public var app: App
    /// Device clock, ms since the Unix epoch.
    public var clock: Int64
    public var resume: Resume
    /// For each session without a cursor: how many of its latest events to replay
    /// (the daemon caps it at 1000).
    public var history: Int

    public init(app: App, resume: Resume = Resume(), history: Int = 0, clock: Date = .now) {
        self.app = app
        self.resume = resume
        self.history = history
        self.clock = clock.unixMilliseconds
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: JSONKey.self)
        try c.put("hello", "t")
        try c.put(app, "app")
        try c.put(clock, "clock")
        try c.put(resume, "resume")
        try c.put(["history": history], "want")
        try Revisions.ours.encode(into: &c)
    }
}

/// A command (docs/spec/05-protocol.md#commands-device--daemon). `commandID` stays the same
/// when the command is sent again; `id` pairs one attempt with its result.
public struct Command: Encodable, Sendable {
    public var id: String?
    public var commandID: String
    /// Device clock when the user acted, ms since the Unix epoch.
    public var sentAt: Int64
    public var op: Op

    public enum Op: Sendable {
        /// `epoch` and `afterSeq` bind a reply to what the user saw (required in sealed
        /// messages). With `command`, a slash command the session offers to run by the agent
        /// (`SlashCommand.Run.agent`): the daemon builds the text the agent gets from it, and
        /// `text` is what the device shows meanwhile (`/name args`).
        case promptSend(
            session: String, text: String, attachments: [String] = [], epoch: Int64? = nil, afterSeq: Int64? = nil,
            command: PromptCommand? = nil)

        /// `digest`, from `approval.requested`, binds the decision to the exact input
        /// (required in sealed messages).
        case approvalDecide(session: String, n: Int64, decision: Decision, reason: String? = nil, digest: String? = nil)
        /// With `gen`, only that turn is stopped (required in sealed messages).
        case turnStop(session: String, gen: Int64? = nil)
        case sessionRcOff(session: String)
        case sessionRename(session: String, label: String)
        /// Takes a disconnected session (rc off, with no launch of it still running) off the
        /// list, even one whose turn still shows running: it closes as at its `SessionEnd`,
        /// and nothing on the Mac stops. Refused while a stop of it is under way. A Mac that
        /// doesn't know it answers `unsupported`.
        case sessionClose(session: String)
        /// Recent directories of `agent` (docs/spec/05-protocol.md#launching): the result's
        /// `data` reads as `LaunchCandidates`.
        case launchCandidates(agent: Agent, query: String? = nil, cursor: String? = nil)
        /// The models of `agent`'s own catalog: `data` reads with `AgentModel.list(data:)`
        /// (an empty list when the Mac has none).
        case launchModels(agent: Agent)
        /// What the agent runs with in `path` (a candidate), or wherever, when nothing is chosen:
        /// `data` has `defaults` (`LaunchSettings.defaults`).
        case launchDefaults(agent: Agent, path: String?)
        /// Starts `agent` in `path` (a candidate). The result's `data.launch` names it. With
        /// `resume` (a `launch.history` entry's `id`), the session continues that
        /// conversation instead of starting a new one, and with `takeOver` the Mac closes the
        /// terminal that has it open first. With `copy` (Codex, where `AtMac.copy` says the Mac
        /// does that) the session goes on in a copy of it, and the conversation stays as it is. With
        /// `read` (Claude Code, where `AtMac.read` says the Mac does that) one open at the Mac is
        /// opened as it is there, and closed nowhere.
        case launchStart(
            agent: Agent, path: String, worktree: Bool = false, prompt: String? = nil, attachments: [String] = [],
            settings: LaunchSettings = LaunchSettings(), resume: String? = nil, takeOver: TakeOver? = nil,
            copy: Bool = false, read: Bool = false)
        /// The agent's past conversations in `path` (a candidate), newest first: `data` has
        /// `conversations` (each `id`, `title?`, `updated_at`, `running?`, `at_mac?`,
        /// `session?`) and
        /// `cursor?`. A Mac that doesn't know it answers `unsupported`.
        case launchHistory(agent: Agent, path: String, cursor: String? = nil)
        /// The settings of a launched session, all of them (one left out is the agent's
        /// default): Claude Code takes them at once, during a turn too; Codex while the
        /// session is idle. The result's `message` says what happens next.
        ///
        /// `keep`: the ones not meant to change. The Mac keeps its own for them, which another
        /// device may have changed meanwhile; one that doesn't know `keep` takes `settings`.
        case launchSettings(session: String, settings: LaunchSettings, keep: Set<LaunchSettings.Name> = [])
        /// Ends a launched session, or a launch (one still starting is cancelled).
        case sessionEnd(EndTarget)
        /// Starts or resumes an upload (docs/spec/05-protocol.md#attachments): the result's
        /// `data` has `attachment_id` and `received`.
        case attachBegin(mime: String, bytes: Int, sha256: String)
        /// `data` (1 to `AttachmentTransfer.chunkSize` bytes) of upload `id`, from `offset`.
        case attachChunk(id: String, offset: Int, data: Data)
        /// Ends upload `id`: the result's `data.attachment` is its attachment object.
        case attachEnd(id: String)
        /// Frees upload `id` that will not be sent: answered ok when it is unknown or already
        /// gone too; `bad_attachment` when an instruction already used it.
        case attachDiscard(id: String)
        /// Up to `AttachmentTransfer.chunkSize` bytes of attachment `id` from `offset`.
        case attachGet(id: String, offset: Int = 0)
        /// Part of the file at `path`, which event `seq` of the session names, from `offset`; with
        /// `asset`, of one its page needs (`FileTransfer`).
        case fileGet(session: String, seq: Int64, path: String, asset: String? = nil, offset: Int = 0)
        /// Words for speech recognition, for a session or a launch candidate's path.
        case vocabGet(VocabSource)
        /// The slash commands a session offers: A daemon too old for it
        /// answers `unsupported`.
        case commandsList(session: String)
        /// Runs a command the daemon runs (`run: daemon`): `context` and `usage`
        /// answer with a `command.output` event; `compact` compacts a launched session's
        /// conversation (Claude Code's as an instruction, Codex's on its app-server).
        case sessionCommand(session: String, name: String, args: String? = nil)
        /// What runs in the background of a session, what is scheduled in it and what ended
        /// last. A Mac too old for it answers `unsupported`.
        case tasksList(session: String)
        /// The end of what `task` wrote, running or ended.
        case taskOutput(session: String, task: String)
        /// What subagent `task` was told, did and said.
        case taskLog(session: String, task: String, page: LogPart = .latest(after: nil))
        /// Ends `task`, or without one all that run and are the session's. One started at the
        /// Mac, or that may have been, ends only by itself, with `mac`.
        case taskStop(session: String, task: String? = nil, mac: Bool = false)
        /// Cancels a schedule, as its `cancel` says.
        case scheduleCancel(session: String, task: String)
        /// Has the Mac let go of a Claude Code conversation it runs for a launched session,
        /// so it can go on at the Mac: at once when idle, else when its turn ends, or at once
        /// with an interrupt (`interrupt`). The result's `data.attach_hint` continues it. A
        /// Mac that doesn't know it answers `unsupported`.
        case sessionRelease(session: String, interrupt: Bool = false)
        /// Has the Mac close the terminal that has a launched session's Claude Code
        /// conversation, so it goes on here. `cancel` takes back a wait for it to be idle.
        case sessionTakeOver(session: String, TakeOver, cancel: Bool = false)
        /// Takes a launched session's Codex thread out of the archive.
        case sessionUnarchive(session: String)
        /// Takes the instruction with command id `prompt` out of the queue, if it still waits there.
        /// For a Mac whose `welcome` says so (`Welcome.Host.promptCancel`).
        case promptCancel(session: String, prompt: String)
        /// Asks in a side chat of the session, whose id this device makes: answered beside the
        /// conversation, as `side.updated` says. For a Mac whose `welcome` says
        /// so (`Welcome.Host.sideChat`).
        case sideAsk(session: String, side: String, text: String)
        /// Gives up question `asked` (its command) of the side chat, if it is still on its way.
        case sideCancel(session: String, side: String, asked: String)
        /// Has the Mac forget the side chat.
        case sideClear(session: String, side: String)
        /// Which notifications this device wants of the Mac, and where they go. For a Mac whose
        /// `welcome` says so (`Welcome.Host.notify`).
        case notifySet(NotifySet)

        /// Which part of a subagent's log the Mac is asked for.
        public enum LogPart: Sendable, Equatable {
            /// The latest, or only what comes after an item.
            case latest(after: String?)
            /// What comes right before an item.
            case before(String)
        }

        /// What `vocab.get` is for: exactly one of the two.
        public enum VocabSource: Sendable, Equatable {
            case session(String)
            case path(String)
        }

        /// What `session.end` ends: exactly one of the two.
        public enum EndTarget: Sendable, Equatable {
            case session(String)
            case launch(String)
        }

        /// Commands that go only over a channel, never in a sealed message: launches,
        /// uploads and downloads, taking a session off the list, and an instruction with
        /// images.
        public var channelOnly: Bool {
            switch self {
            case .launchCandidates, .launchModels, .launchDefaults, .launchStart, .launchHistory, .launchSettings, .sessionEnd, .sessionClose,
                 .sessionRelease, .sessionTakeOver, .sessionUnarchive, .attachBegin, .attachChunk,
                 .attachEnd, .attachDiscard, .attachGet, .fileGet, .vocabGet, .commandsList, .sessionCommand,
                 .promptCancel, .sideAsk, .sideCancel, .sideClear, .notifySet,
                 .tasksList, .taskOutput, .taskLog, .taskStop, .scheduleCancel:
                true
            case .promptSend(_, _, let attachments, _, _, _): !attachments.isEmpty
            default: false
            }
        }
    }

    /// The ops of the commands that go only over a channel (`Op.channelOnly`; a
    /// `prompt.send` too when it has attachments, `Command.channelOnly(_:)`).
    public static let channelOnlyOps: Set<String> = [
        "launch.candidates", "launch.models", "launch.defaults", "launch.start", "launch.settings", "session.end",
        "attach.begin", "attach.chunk", "attach.end",
        "attach.discard", "attach.get", "file.get", "vocab.get", "commands.list", "session.command", "session.close", "launch.history",
        "session.release", "session.take_over", "session.unarchive", "prompt.cancel", "side.ask", "side.cancel",
        "side.clear", "notify.set",
        "tasks.list", "task.output", "task.stop", "schedule.cancel",
    ]

    /// Whether a command, as JSON, goes only over a channel.
    public static func channelOnly(_ object: [String: JSONValue]) -> Bool {
        guard case .string(let op)? = object["op"] else { return false }
        if channelOnlyOps.contains(op) { return true }
        if case .array(let ids)? = object["attachments"], !ids.isEmpty { return true }
        return false
    }

    public init(_ op: Op, id: String? = UUIDv7.make(), commandID: String = UUIDv7.make(), sentAt: Date = .now) {
        self.op = op
        self.id = id
        self.commandID = commandID
        self.sentAt = sentAt.unixMilliseconds
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: JSONKey.self)
        try c.put("cmd", "t")
        try c.put(id, "id")
        try c.put(commandID, "command_id")
        try c.put(sentAt, "sent_at")
        switch op {
        case .promptSend(let s, let text, let attachments, let epoch, let afterSeq, let command):
            try c.put("prompt.send", "op")
            try c.put(s, "s")
            try c.put(text, "text")
            if !attachments.isEmpty { try c.put(attachments, "attachments") }
            try c.put(epoch, "epoch")
            try c.put(afterSeq, "after_seq")
            try c.put(command?.json, "command")
        case .approvalDecide(let s, let n, let decision, let reason, let digest):
            try c.put("approval.decide", "op")
            try c.put(s, "s")
            try c.put(n, "n")
            try c.put(decision, "decision")
            try c.put(reason, "reason")
            try c.put(digest, "digest")
        case .turnStop(let s, let gen):
            try c.put("turn.stop", "op")
            try c.put(s, "s")
            try c.put(gen, "gen")
        case .sessionRcOff(let s):
            try c.put("session.rc_off", "op")
            try c.put(s, "s")
        case .sessionRename(let s, let label):
            try c.put("session.rename", "op")
            try c.put(s, "s")
            try c.put(label, "label")
        case .sessionClose(let s):
            try c.put("session.close", "op")
            try c.put(s, "s")
        case .sessionRelease(let s, let interrupt):
            try c.put("session.release", "op")
            try c.put(s, "s")
            if interrupt { try c.put(true, "interrupt") }
        case .sessionTakeOver(let s, let how, let cancel):
            try c.put("session.take_over", "op")
            try c.put(s, "s")
            try c.put(how.hold, "hold")
            if how.interrupt { try c.put(true, "interrupt") }
            if how.whenIdle || cancel { try c.put(!cancel, "when_idle") }
        case .sessionUnarchive(let s):
            try c.put("session.unarchive", "op")
            try c.put(s, "s")
        case .launchCandidates(let agent, let query, let cursor):
            try c.put("launch.candidates", "op")
            try c.put(agent, "agent")
            try c.put(query, "query")
            try c.put(cursor, "cursor")
        case .launchModels(let agent):
            try c.put("launch.models", "op")
            try c.put(agent, "agent")
        case .launchDefaults(let agent, let path):
            try c.put("launch.defaults", "op")
            try c.put(agent, "agent")
            try c.put(path, "path")
        case .launchStart(let agent, let path, let worktree, let prompt, let attachments, let settings, let resume, let takeOver, let copy,
                          let read):
            try c.put("launch.start", "op")
            try c.put(agent, "agent")
            try c.put(path, "path")
            if worktree { try c.put(true, "worktree") }
            try c.put(prompt, "prompt")
            if !attachments.isEmpty { try c.put(attachments, "attachments") }
            try c.put(settings.model, "model")
            try c.put(settings.effort, "effort")
            try c.put(settings.mode, "mode")
            try c.put(resume, "resume")
            try c.put(takeOver?.json, "take_over")
            if copy { try c.put(true, "copy") }
            if read { try c.put(true, "read") }
        case .launchHistory(let agent, let path, let cursor):
            try c.put("launch.history", "op")
            try c.put(agent, "agent")
            try c.put(path, "path")
            try c.put(cursor, "cursor")
        case .launchSettings(let s, let settings, let keep):
            try c.put("launch.settings", "op")
            try c.put(s, "s")
            try c.put(settings.model, "model")
            try c.put(settings.effort, "effort")
            try c.put(settings.mode, "mode")
            if !keep.isEmpty { try c.put(keep.map(\.rawValue).sorted(), "keep") }
        case .attachBegin(let mime, let bytes, let sha256):
            try c.put("attach.begin", "op")
            try c.put(mime, "mime")
            try c.put(bytes, "bytes")
            try c.put(sha256, "sha256")
        case .attachChunk(let id, let offset, let data):
            try c.put("attach.chunk", "op")
            try c.put(id, "attachment_id")
            try c.put(offset, "offset")
            try c.put(data.base64EncodedString(), "data")
        case .attachEnd(let id):
            try c.put("attach.end", "op")
            try c.put(id, "attachment_id")
        case .attachDiscard(let id):
            try c.put("attach.discard", "op")
            try c.put(id, "attachment_id")
        case .attachGet(let id, let offset):
            try c.put("attach.get", "op")
            try c.put(id, "attachment_id")
            if offset > 0 { try c.put(offset, "offset") }
        case .fileGet(let session, let seq, let path, let asset, let offset):
            try c.put("file.get", "op")
            try c.put(session, "s")
            try c.put(seq, "seq")
            try c.put(path, "path")
            if let asset { try c.put(asset, "asset") }
            if offset > 0 { try c.put(offset, "offset") }
        case .vocabGet(let source):
            try c.put("vocab.get", "op")
            switch source {
            case .session(let s): try c.put(s, "s")
            case .path(let path): try c.put(path, "path")
            }
        case .commandsList(let s):
            try c.put("commands.list", "op")
            try c.put(s, "s")
        case .sessionCommand(let s, let name, let args):
            try c.put("session.command", "op")
            try c.put(s, "s")
            try c.put(name, "name")
            try c.put(args, "args")
        case .promptCancel(let s, let prompt):
            try c.put("prompt.cancel", "op")
            try c.put(s, "s")
            try c.put(prompt, "prompt")
        case .sideAsk(let s, let side, let text):
            try c.put("side.ask", "op")
            try c.put(s, "s")
            try c.put(side, "side")
            try c.put(text, "text")
        case .sideCancel(let s, let side, let asked):
            try c.put("side.cancel", "op")
            try c.put(s, "s")
            try c.put(side, "side")
            try c.put(asked, "asked")
        case .sideClear(let s, let side):
            try c.put("side.clear", "op")
            try c.put(s, "s")
            try c.put(side, "side")
        case .notifySet(let set):
            try c.put("notify.set", "op")
            try c.put(set.on, "on")
            try c.put(set.address, "address")
            try c.put(set.key, "key")
            if !set.hubs.isEmpty { try c.put(set.hubs, "hubs") }
        case .tasksList(let s):
            try c.put("tasks.list", "op")
            try c.put(s, "s")
        case .taskOutput(let s, let task):
            try c.put("task.output", "op")
            try c.put(s, "s")
            try c.put(task, "task")
        case .taskLog(let s, let task, let page):
            try c.put("task.log", "op")
            try c.put(s, "s")
            try c.put(task, "task")
            switch page {
            case .latest(let after): try c.put(after, "after")
            case .before(let id): try c.put(id, "before")
            }
        case .taskStop(let s, let task, let mac):
            try c.put("task.stop", "op")
            try c.put(s, "s")
            try c.put(task, "task")
            if mac { try c.put(true, "mac") }
        case .scheduleCancel(let s, let task):
            try c.put("schedule.cancel", "op")
            try c.put(s, "s")
            try c.put(task, "task")
        case .sessionEnd(let target):
            try c.put("session.end", "op")
            switch target {
            case .session(let s): try c.put(s, "s")
            case .launch(let launch): try c.put(launch, "launch")
            }
        }
    }
}

// MARK: - Daemon to device

/// A message from the daemon on a device channel.
public enum ServerMessage: Decodable, Sendable {
    case welcome(Welcome)
    /// The replay after `welcome` is complete. Events before it are history: they fill the
    /// timeline but don't change a session's state, which `welcome` gave. Later ones are live.
    case caughtUp
    /// Host details that changed while the channel is open.
    case host(HostUpdate)
    /// An entry of a session's event log, or of the Mac's own: what it says is the app core's to
    /// read (daemon/crates/denrei-app).
    case event
    case result(CommandResult)
    /// The answer to the device's `{"t":"unpaired"}`: the Mac removed it, as of the
    /// enrollment named.
    case unpairedAck(enrollment: Int64?)
    /// In place of `welcome`: the daemon doesn't serve this device, and says why.
    case refused(Refused)
    /// The answer to a side question so far, which the app core reads too.
    case sidePartial
    /// A message type this version doesn't know.
    case unknown(type: String)

    public init(json: Data) throws {
        self = try JSONDecoder().decode(Self.self, from: json)
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        switch try c.req("t") as String {
        case "welcome": self = .welcome(try Welcome(from: decoder))
        case "caught_up": self = .caughtUp
        case "host": self = .host(try HostUpdate(from: decoder))
        case "event":
            _ = (try c.req("s") as String, try c.req("seq") as Int64, try c.req("kind") as String)
            self = .event
        case "result": self = .result(try CommandResult(from: decoder))
        case "unpaired.ack": self = .unpairedAck(enrollment: try c.decodeIfPresent(Int64.self, forKey: JSONKey("enrollment")))
        case "refused": self = .refused(try Refused(from: decoder))
        case "side.partial":
            for field in ["s", "side", "command_id", "text"] { _ = try c.req(field) as String }
            self = .sidePartial
        case let t: self = .unknown(type: t)
        }
    }
}

/// Why the daemon doesn't serve a device channel (docs/spec/05-protocol.md#hello).
public struct Refused: Decodable, Sendable, Equatable {
    /// `outdated`: one side is too old for the other, which `message` says by its code.
    public var code: String
    public var message: MacText
    /// The revisions the daemon speaks.
    public var revisions: Revisions

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        code = c.get("code", "")
        message = MacText(c.get("message", ""), detail: c.opt("detail"))
        revisions = try Revisions(c)
    }

    /// What the refusal means for this device.
    var error: ConnectionError {
        Refused.error(code: code, message: message, name: nil)
    }

    /// The error of a refusal with `code` and `message`: which side is too old when the code
    /// says so, else the Mac's words. `name` is the Mac's, if known.
    static func error(code: String?, message: MacText, name: String?) -> ConnectionError {
        guard code == "outdated" else { return .macRefused(message) }
        switch message.code {
        case "app_too_old": return .outdated(.app)
        case "mac_too_old": return .outdated(.mac(name: name))
        default: return .macRefused(message)
        }
    }
}

/// Host details that changed; absent fields are unchanged.
public struct HostUpdate: Decodable, Sendable {
    /// The host's current discovery key with its epoch. `nil` when either is absent or
    /// invalid.
    public var discoveryKey: DiscoveryKey?
    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        discoveryKey = DiscoveryKey(c)
    }
}

/// A discovery key with its epoch, as messages carry them. The host counts its keys from 1,
/// one more each time it replaces the key; a device keeps the key of the highest epoch it
/// has seen (`PairedHost.update(discoveryKey:)`), so no message can bring an older key back.
public struct DiscoveryKey: Sendable, Equatable {
    /// 32 bytes.
    public var key: Data
    /// 1 or more.
    public var epoch: UInt64

    public init(key: Data, epoch: UInt64) {
        self.key = key
        self.epoch = epoch
    }

    /// From a message's `discovery_key` (base64url) and `discovery_epoch`: `nil` unless the
    /// key is 32 bytes and the epoch a positive integer.
    public init?(key text: String?, epoch: UInt64?) {
        guard let text, let key = try? Base64URL.decode(text), key.count == 32, let epoch, epoch > 0 else { return nil }
        self.init(key: key, epoch: epoch)
    }

    /// From the `discovery_key` and `discovery_epoch` fields of a message. One that can't be
    /// read is ignored: the device keeps the key it has.
    init?(_ c: KeyedDecodingContainer<JSONKey>) {
        self.init(key: c.opt("discovery_key"), epoch: c.opt("discovery_epoch"))
    }
}

/// What of `welcome` is about the Mac and the connection; its sessions and launches are the app
/// core's to read.
public struct Welcome: Decodable, Sendable {
    public struct Host: Decodable, Sendable {
        public var name: String
        public var version: String
        /// Agent versions, by agent.
        public var agents: [String: String]
        /// The host's current discovery key with its epoch, which the device keeps
        /// (`PairedHost.update(discoveryKey:)`). `nil` when either is absent or invalid.
        public var discoveryKey: DiscoveryKey?
        /// The device's grant for the relay, issued anew on every `welcome`
        /// (`PairedHost.update(grant:)` checks it). `nil` when absent or malformed.
        public var grant: Signed?
        /// The device's current enrollment (its `added_at`, ms), which its sealed messages
        /// carry (`PairedHost.update(enrollment:)`). `nil` when absent or invalid.
        public var enrollment: Int64?
        /// False when the Mac uses the local network only: the device then doesn't try the
        /// internet path (`PairedHost.update(localOnly:)`). Absent: true.
        public var internet: Bool
        /// True when the Mac relays channels to other Macs on its network
        /// (`PairedHost.update(hub:)`). Absent: false.
        public var hub: Bool
        /// The Mac's own addresses on its local path (`ip:port`, `[ip]:port`), which the
        /// device links Macs by (`PairedHost.update(addresses:)`). Absent: none.
        public var addrs: [String]
        /// True when the Mac answers side questions (`Command.Op.sideAsk`). Absent: false.
        public var sideChat: Bool
        /// True when an instruction that waits in the queue can be cancelled
        /// (`Command.Op.promptCancel`). Absent: false.
        public var promptCancel: Bool
        /// True when the Mac takes notification addresses (`Command.Op.notifySet`). Absent: false.
        public var notify: Bool
        /// True when the Mac, as a hub, passes on the notifications of other Macs. Absent: false.
        public var hubNotify: Bool

        public init(from decoder: any Decoder) throws {
            let c = try decoder.container(keyedBy: JSONKey.self)
            name = c.get("name", "")
            version = c.get("version", "")
            agents = c.get("agents", [:])
            discoveryKey = DiscoveryKey(c)
            grant = c.opt("grant")
            enrollment = c.opt("enrollment")
            internet = c.get("internet", true)
            hub = c.get("hub", false)
            // One that isn't a string is skipped.
            addrs = (c.opt("addrs") as [Lenient<String>]?)?.compactMap(\.value) ?? []
            sideChat = c.get("side_chat", false)
            promptCancel = c.get("prompt_cancel", false)
            notify = c.get("notify", false)
            hubNotify = c.get("hub_notify", false)
        }
    }

    public var host: Host
    /// Daemon clock, ms since the Unix epoch.
    public var clock: Int64
    /// The revisions the daemon speaks.
    public var revisions: Revisions

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        host = try c.req("host")
        clock = c.get("clock", 0)
        revisions = try Revisions(c)
    }
}

/// Decodes to `nil` instead of failing.
struct Lenient<T: Decodable>: Decodable {
    let value: T?
    init(from decoder: any Decoder) throws { value = try? T(from: decoder) }
}

/// What has a conversation at the Mac (`mac` of a session's `launch`, and of a
/// conversation of `launch.history`).
public struct AtMac: Sendable, Equatable {
    public enum Place: String, Sendable {
        case terminal
        /// The Claude desktop app.
        case claudeApp = "claude_app"
        case other
        /// Codex: an app with a Codex of its own (`app`).
        case codexApp = "codex_app"
        /// Codex: another Codex than the one the Mac's denrei shares.
        case codex
        case unknown
    }

    public enum State: String, Sendable {
        case idle
        /// A turn runs there.
        case busy
        /// A turn waits for the user there.
        case waiting
        /// Something it started runs there, or is scheduled.
        case background
        /// Suspended in its terminal (Ctrl-Z).
        case suspended
        case unknown
    }

    public var place: Place
    public var state: State
    /// Since when it is in that state, if the Mac knows.
    public var since: Date?
    /// Names the terminal's process, when the Mac can close it for this device to go on
    /// (`TakeOver`); nil when it can't.
    public var hold: String?
    /// It is also connected to the Claude app's Remote Control.
    public var remote = false
    /// The Mac closes it there once it is idle, as a device asked.
    public var whenIdle = false
    /// The Mac is closing it now.
    public var closing = false
    /// With `codexApp`: the app's name (`ChatGPT`).
    public var app: String?
    /// This device can go on in a copy of the conversation (`launch.start` with `copy`).
    public var copy = false
    /// A terminal, idle: something is scheduled in it (`/loop`), which runs again here only from
    /// the next instruction on.
    public var scheduled = false
    /// Claude Code: this device can open the conversation as it is there, with nothing closed at the
    /// Mac (`launch.start` with `read`).
    public var read = false

    /// Opening it changes nothing at the Mac: it is read here until it goes on here.
    public var opens: Bool { copy || read }

    public init(place: Place, state: State, hold: String? = nil) {
        self.place = place
        self.state = state
        self.hold = hold
    }

    /// Values this app doesn't know read as `unknown`.
    public init?(_ json: JSONValue?) {
        guard case .object(let o)? = json else { return nil }
        func text(_ key: String) -> String {
            if case .string(let s)? = o[key] { s } else { "" }
        }
        place = Place(rawValue: text("place")) ?? .unknown
        state = State(rawValue: text("state")) ?? .unknown
        if case .integer(let ms)? = o["since"] { since = Date(timeIntervalSince1970: Double(ms) / 1000) }
        if o["take_over"] == .bool(true), !text("hold").isEmpty { hold = text("hold") }
        remote = o["remote"] == .bool(true)
        whenIdle = o["when_idle"] == .bool(true)
        closing = o["closing"] == .bool(true)
        if !text("app").isEmpty { app = text("app") }
        copy = o["copy"] == .bool(true)
        read = o["read"] == .bool(true)
        scheduled = o["scheduled"] == .bool(true)
    }

    /// A turn is under way there.
    public var working: Bool { state == .busy || state == .waiting }
}

/// Going on with a conversation a terminal at the Mac has open: the Mac closes it there first
/// (`session.take_over`, and `take_over` of `launch.start`).
public struct TakeOver: Sendable, Equatable, Codable {
    /// The process the user was shown (`AtMac.hold`): no other is closed.
    public var hold: String
    /// Also while it works there: what runs is stopped.
    public var interrupt: Bool
    /// While it works there: once it is done.
    public var whenIdle: Bool

    public init(hold: String, interrupt: Bool = false, whenIdle: Bool = false) {
        self.hold = hold
        self.interrupt = interrupt
        self.whenIdle = whenIdle
    }

    var json: JSONValue {
        var o: [String: JSONValue] = ["hold": .string(hold)]
        if interrupt { o["interrupt"] = .bool(true) }
        if whenIdle { o["when_idle"] = .bool(true) }
        return .object(o)
    }
}

/// A session's state, in `welcome` and in `session.updated` events.
public struct SessionSummary: Decodable, Sendable, Identifiable {
    public var id: String
    public var agent: Agent
    public var cwd: String
    /// The user's name for it (`session.rename`).
    public var label: String?
    public var surface: Surface
    /// Whether the session is connected to devices (remote control on).
    public var rc: Bool
    public var status: SessionStatus
    public var turn: TurnState
    /// Instructions waiting for delivery.
    public var queue: Int
    /// For a launched Claude Code session: where its conversation is. `daemon` (the Mac's
    /// denrei runs it), `released` (nothing runs it; the next instruction starts it again)
    /// or `mac` (it is open at the Mac, and instructions wait). Nil for Codex, and from a Mac
    /// that doesn't say.
    public var launchHeld: String?
    /// What has the conversation at the Mac: Claude Code, while `launchHeld` is `mac`; Codex, while
    /// another Codex than the one the Mac's denrei shares has it. Nil from a Mac that doesn't say.
    public var launchMac: AtMac?
    /// For launched sessions: the launch id.
    public var launchID: String?
    /// For launched sessions: the settings it runs with.
    public var launchSettings = LaunchSettings()
    /// For launched sessions: Claude Code is restarting with new settings.
    public var launchRestarting = false
    /// While `launchRestarting`, why: `settings` (new settings) or `compact` (compacting the
    /// conversation, then resuming). Nil for a wake, and from a daemon that doesn't say.
    public var launchRestartReason: String?
    /// Claude Code: the background tasks its turn left running.
    public var background: [BackgroundTask] = []
    /// The subagents running now, oldest first.
    public var subagents: [Subagent] = []
    /// The turn that runs was started at the Mac.
    public var turnAtMac = false

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        id = try c.req("id")
        agent = c.get("agent", "")
        cwd = c.get("cwd", "")
        label = c.opt("label")
        surface = c.get("surface", "")
        rc = c.get("rc", false)
        status = c.get("status", "")
        turn = c.get("turn", "")
        queue = c.get("queue", 0)
        let launch: [String: JSONValue]? = c.opt("launch")
        if case .string(let id) = launch?["id"] { launchID = id }
        if case .string(let held) = launch?["held"] { launchHeld = held }
        launchMac = AtMac(launch?["mac"])
        launchSettings = LaunchSettings(json: launch?["settings"])
        if case .bool(true) = launch?["restarting"] { launchRestarting = true }
        if case .string(let reason) = launch?["restart_reason"] { launchRestartReason = reason }
        background = c.get("background", [])
        subagents = c.get("subagents", [])
        turnAtMac = c.get("turn_at_mac", false)
    }
}

/// A background task an agent left running (`session.updated` `background`).
public struct BackgroundTask: Decodable, Sendable, Equatable, Identifiable {
    public var id: String
    /// `shell`, `subagent`, `schedule` (a prompt scheduled in the session, its
    /// `description`), or another kind the agent names.
    public var kind: String
    /// What the agent said it does.
    public var description: String
    /// A subagent's type, such as `Explore`.
    public var agentType: String?
    /// `mac` for one started at the Mac, `unsure` for one that may have been: ending the session
    /// leaves it. Nil for the session's own.
    public var by: String?

    public init(id: String, kind: String, description: String = "", agentType: String? = nil, by: String? = nil) {
        self.id = id
        self.kind = kind
        self.description = description
        self.agentType = agentType
        self.by = by
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        id = try c.req("id")
        kind = c.get("kind", "")
        description = c.get("description", "")
        agentType = c.opt("agent_type")
        by = c.opt("by")
    }
}

/// A running subagent (`session.updated` `subagents`).
public struct Subagent: Decodable, Sendable, Equatable, Identifiable {
    public var id: String
    /// Its type, such as `Explore` (Claude Code) or `default` (Codex).
    public var agentType: String?

    public init(id: String, agentType: String? = nil) {
        self.id = id
        self.agentType = agentType
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        id = try c.req("id")
        agentType = c.opt("agent_type")
    }
}

/// The daemon's answer to a command.
public struct CommandResult: Decodable, Sendable {
    public var id: String?
    public var commandID: String
    public var ok: Bool
    public var code: String?
    public var message: MacText?
    public var data: JSONValue?

    /// A result made on this device, for a command that couldn't be sent at all.
    public init(commandID: String, ok: Bool, code: String?, message: MacText?) {
        id = commandID
        self.commandID = commandID
        self.ok = ok
        self.code = code
        self.message = message
        data = nil
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        id = c.opt("id")
        commandID = c.get("command_id", "")
        ok = try c.req("ok")
        code = c.opt("code")
        message = (c.opt("message") as String?).map { MacText($0, detail: c.opt("detail")) }
        data = c.opt("data")
    }
}

// MARK: - Pairing channels

/// The device's request on a pairing channel (docs/spec/05-protocol.md#pairing-messages).
struct PairRequest: Encodable, Sendable {
    var name: String
    var model: String
    /// Uncompressed SEC1 keys, base64url.
    var signKey: String
    var boxKey: String
    /// `Sign(sign_key, "denrei-pair/1" || TH3)`, base64url.
    var proof: String

    func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: JSONKey.self)
        try c.put("pair", "t")
        try c.put(name, "name")
        try c.put(model, "model")
        try c.put(signKey, "sign_key")
        try c.put(boxKey, "box_key")
        try c.put(proof, "proof")
        try Revisions.ours.encode(into: &c)
    }
}

/// The daemon's first message on a pairing channel once the request checks out: the Mac
/// shows the words now, under its name.
struct PairHost: Decodable, Sendable {
    var name: String
    /// The revisions the daemon speaks.
    var revisions: Revisions

    init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        guard try c.req("t") as String == "pair.host" else {
            throw DecodingError.dataCorruptedError(forKey: JSONKey("t"), in: c, debugDescription: "expected pair.host")
        }
        name = try c.req("name")
        revisions = try Revisions(c)
    }
}

/// The device's side of the decision: the user tapped Words match (`ok`), or cancelled. A
/// cancel because the Mac's revisions don't fit this app's says which side is too old, so the
/// Mac's pairing window can say which to update; a daemon that doesn't know it shows a plain
/// cancel.
struct PairConfirm: Encodable, Sendable {
    var ok: Bool
    var outdated: ConnectionError.Outdated? = nil

    func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: JSONKey.self)
        try c.put("pair.confirm", "t")
        try c.put(ok, "ok")
        if let outdated, !ok {
            try c.put("outdated", "code")
            let side = switch outdated {
            case .app: "app_too_old"
            case .mac: "mac_too_old"
            }
            try c.put(["code": side], "detail")
        }
    }
}

/// The daemon's answer on a pairing channel.
struct PairResponse: Decodable, Sendable {
    struct Host: Decodable, Sendable {
        var id: String
        var name: String
        var boxKey: String
        var discoveryKey: String?
        var discoveryEpoch: UInt64?
        /// The device's grant for the relay; one that can't be read is left out.
        var grant: Signed?
        /// The new enrollment's `added_at` (ms), which the device's sealed messages carry.
        var enrollment: Int64?

        init(from decoder: any Decoder) throws {
            let c = try decoder.container(keyedBy: JSONKey.self)
            id = try c.req("id")
            name = try c.req("name")
            boxKey = try c.req("box_key")
            // A value of the wrong type fails the answer rather than reading as absent.
            discoveryKey = try c.decodeIfPresent(String.self, forKey: JSONKey("discovery_key"))
            discoveryEpoch = try c.decodeIfPresent(UInt64.self, forKey: JSONKey("discovery_epoch"))
            grant = c.opt("grant")
            enrollment = try c.decodeIfPresent(Int64.self, forKey: JSONKey("enrollment"))
        }
    }

    var ok: Bool
    var host: Host?
    /// Why it failed, when the daemon says: `cancelled` (at the Mac), `expired`, or
    /// `outdated` (one side is too old for the other).
    var code: String?
    var message: MacText?
    /// The revisions the daemon speaks: the same as in `pair.host`, which the app checked.
    var revisions: Revisions

    init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        guard try c.req("t") as String == "paired" else {
            throw DecodingError.dataCorruptedError(forKey: JSONKey("t"), in: c, debugDescription: "expected paired")
        }
        ok = try c.req("ok")
        host = try c.decodeIfPresent(Host.self, forKey: JSONKey("host"))
        code = c.opt("code")
        message = (c.opt("message") as String?).map { MacText($0, detail: c.opt("detail")) }
        revisions = try Revisions(c)
    }
}

// MARK: - Helpers

/// UUID version 7 (RFC 9562): a 48-bit Unix time in ms, then random bits. Used for command ids.
public enum UUIDv7 {
    public static func make(at date: Date = .now) -> String {
        var bytes = (0..<16).map { _ in UInt8.random(in: .min ... .max) }
        let ms = UInt64(max(0, date.unixMilliseconds))
        for i in 0..<6 { bytes[i] = UInt8(truncatingIfNeeded: ms >> (8 * (5 - i))) }
        bytes[6] = 0x70 | bytes[6] & 0x0f
        bytes[8] = 0x80 | bytes[8] & 0x3f
        let u = (bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                 bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15])
        return UUID(uuid: u).uuidString.lowercased()
    }
}

extension Date {
    public var unixMilliseconds: Int64 { Int64((timeIntervalSince1970 * 1000).rounded(.down)) }
}
