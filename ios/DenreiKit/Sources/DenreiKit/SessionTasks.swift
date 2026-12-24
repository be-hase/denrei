import Foundation

/// A command or subagent the agent runs beside its turn, one that did, or a prompt it
/// scheduled for later: an entry of `tasks.list`
/// (docs/spec/05-protocol.md#background-tasks).
public struct SessionTask: Decodable, Sendable, Equatable, Identifiable {
    public enum Kind: Sendable, Equatable {
        case command, subagent, schedule
        /// One this version doesn't know.
        case other
    }

    public enum State: String, Sendable {
        case running, scheduled, done, failed, stopped
        /// How it ended isn't known; or a state this version doesn't know.
        case ended
    }

    /// Who started it, when it isn't the session.
    public enum Starter: Sendable, Equatable {
        case mac
        /// It may have been the Mac.
        case unsure
    }

    public enum Cancel: Sendable, Equatable {
        /// With every other schedule that says so.
        case together
        /// The agent is asked to, in a turn.
        case ask
    }

    public var id: String
    public var kind: Kind
    public var state: State
    /// What the agent said it does, or its command line; a schedule's prompt.
    public var title: String
    /// The command line, when it is more than `title` says.
    public var command: String?
    /// A subagent's type, such as `Explore`.
    public var agentType: String?
    public var startedAt: Date?
    public var endedAt: Date?
    public var exit: Int64?
    public var by: Starter?
    /// `task.stop` ends it.
    public var canStop: Bool
    /// A schedule: when it comes next, and whether it comes again and again.
    public var nextAt: Date?
    public var recurring: Bool
    public var cancel: Cancel?
    /// A subagent that runs: how many tools it has called, if the Mac knows, and the one it
    /// waits for.
    public var calls: Int?
    public var tool: String?

    public init(
        id: String, kind: Kind, state: State, title: String = "", command: String? = nil, agentType: String? = nil,
        startedAt: Date? = nil, endedAt: Date? = nil, exit: Int64? = nil, by: Starter? = nil, canStop: Bool = false,
        nextAt: Date? = nil, recurring: Bool = false, cancel: Cancel? = nil,
        calls: Int? = nil, tool: String? = nil
    ) {
        self.id = id
        self.kind = kind
        self.state = state
        self.title = title
        self.command = command
        self.agentType = agentType
        self.startedAt = startedAt
        self.endedAt = endedAt
        self.exit = exit
        self.by = by
        self.canStop = canStop
        self.nextAt = nextAt
        self.recurring = recurring
        self.cancel = cancel
        self.calls = calls
        self.tool = tool
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: JSONKey.self)
        id = try c.req("id")
        kind = switch try c.req("kind") as String {
        case "shell": .command
        case "subagent": .subagent
        case "schedule": .schedule
        default: .other
        }
        state = State(rawValue: try c.req("state")) ?? .ended
        title = c.get("title", "")
        command = c.opt("command")
        agentType = c.opt("agent_type")
        let time = { (key: String) in
            (c.opt(key) as Int64?).map { Date(timeIntervalSince1970: Double($0) / 1000) }
        }
        startedAt = time("started_at")
        endedAt = time("ended_at")
        exit = c.opt("exit")
        by = switch c.opt("by") as String? {
        case nil: nil
        case "mac": .mac
        default: .unsure
        }
        canStop = c.get("can_stop", false)
        nextAt = time("next_at")
        recurring = c.get("recurring", false)
        cancel = switch c.opt("cancel") as String? {
        case "together": .together
        case "ask": .ask
        default: nil
        }
        calls = c.opt("calls")
        tool = c.opt("tool")
    }

    /// The tasks of a `tasks.list` result, in the Mac's order; an entry that can't be read is
    /// skipped.
    public static func list(data: JSONValue?) -> [SessionTask] {
        guard case .object(let fields)? = data, case .array(let entries)? = fields["tasks"] else { return [] }
        return entries.compactMap { entry in
            (try? JSONEncoder().encode(entry)).flatMap { try? JSONDecoder().decode(SessionTask.self, from: $0) }
        }
    }
}

/// The end of what a task wrote (`task.output`): plain text, masked by the Mac.
public struct SessionTaskOutput: Sendable, Equatable {
    public var text: String
    /// There was more before it.
    public var truncated: Bool
    /// It isn't text.
    public var binary: Bool
    /// The task's state as it was read.
    public var state: SessionTask.State

    public init(text: String, truncated: Bool = false, binary: Bool = false, state: SessionTask.State = .running) {
        self.text = text
        self.truncated = truncated
        self.binary = binary
        self.state = state
    }

    /// From a result's `data`.
    public init?(data: JSONValue?) {
        guard case .object(let fields)? = data, case .string(let text)? = fields["text"] else { return nil }
        var state = SessionTask.State.ended
        if case .string(let s)? = fields["state"] { state = SessionTask.State(rawValue: s) ?? .ended }
        self.init(text: text, truncated: fields["truncated"] == .bool(true), binary: fields["binary"] == .bool(true),
                  state: state)
    }
}
