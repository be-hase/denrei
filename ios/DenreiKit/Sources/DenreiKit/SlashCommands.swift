import Foundation

/// A slash command named in an instruction (`prompt.send` `command`, and the `message.user`
/// event the instruction becomes): the daemon builds the text the agent gets from it
/// (docs/spec/05-protocol.md#slash-commands).
public struct PromptCommand: Sendable, Equatable, Hashable {
    /// The command's name, without `/` or `$`.
    public var name: String
    /// What follows the name; empty when there is nothing.
    public var args: String

    public init(name: String, args: String = "") {
        self.name = name
        self.args = args
    }

    /// From a message's `command` object; nil without a name.
    public init?(json: JSONValue?) {
        guard case .object(let fields)? = json, case .string(let name)? = fields["name"], !name.isEmpty else { return nil }
        self.name = name
        if case .string(let args)? = fields["args"] { self.args = args } else { args = "" }
    }

    /// What a session of `agent` gets for it: `/name args` (Claude Code) or `$name args` (a
    /// Codex skill). Send it as the instruction's `text`: a Mac that doesn't know `command`
    /// delivers that as it is.
    public func text(for agent: Agent) -> String {
        let sigil = agent == .codex ? "$" : "/"
        let args = args.trimmingCharacters(in: .whitespaces)
        return args.isEmpty ? "\(sigil)\(name)" : "\(sigil)\(name) \(args)"
    }

    var json: [String: String] { args.isEmpty ? ["name": name] : ["name": name, "args": args] }
}

/// A command a session offers, as `commands.list` gives it.
public struct SlashCommand: Sendable, Equatable, Hashable, Identifiable {
    /// How a command runs when it is chosen.
    public enum Run: String, Sendable {
        /// Sent to the agent as an instruction: `prompt.send` with `command`.
        case agent
        /// Run by the daemon: `session.command`.
        case daemon
        /// Changes the launched session's settings: `launch.settings` (`/model`, `/effort`).
        case settings
        /// Ends the session and launches a new one in the same place: `session.end`, then
        /// `launch.start` (`/clear`, Codex's `/new`).
        case newSession = "new_session"
        /// Shown but not offered: `why` says why.
        case none
    }

    public var id: String { name }
    /// Without `/` or `$`; a plugin's or a nested one's has `:` in it.
    public var name: String
    public var description: String
    /// What the arguments are, as the command says.
    public var hint: String?
    /// `builtin`, `custom` or `skill`.
    public var kind: String
    /// Where it comes from: `project`, `user`, `plugin:<name>`, or another the agent names.
    public var source: String?
    /// How it runs; one this version doesn't know reads as `none`.
    public var run: Run
    /// Why `run` is `none`: `launched_only` (only a session launched from a device runs it)
    /// or `user_only` (its author keeps it from being run by the model, which is how a
    /// device's instruction runs it).
    public var why: String?

    public init(
        name: String, description: String = "", hint: String? = nil, kind: String = "custom", source: String? = nil,
        run: Run = .agent, why: String? = nil
    ) {
        self.name = name
        self.description = description
        self.hint = hint
        self.kind = kind
        self.source = source
        self.run = run
        self.why = why
    }

    /// From an entry of `data.commands`: nil without a name.
    public init?(json: JSONValue) {
        guard case .object(let fields) = json, case .string(let name)? = fields["name"], !name.isEmpty else { return nil }
        func string(_ key: String) -> String? {
            if case .string(let v)? = fields[key] { return v }
            return nil
        }
        self.name = name
        description = string("description") ?? ""
        hint = string("hint")
        kind = string("kind") ?? "custom"
        source = string("source")
        run = string("run").flatMap(Run.init(rawValue:)) ?? .none
        why = string("why")
    }

    /// The commands of a `commands.list` result's `data`, in its order; an entry that can't be
    /// read, or names a command already listed, is skipped.
    public static func list(data: JSONValue?) -> [SlashCommand] {
        guard case .object(let fields)? = data, case .array(let entries)? = fields["commands"] else { return [] }
        var out: [SlashCommand] = []
        for entry in entries {
            if let c = SlashCommand(json: entry), !out.contains(where: { $0.name == c.name }) { out.append(c) }
        }
        return out
    }

    /// When the daemon read the list (`data.fresh_at`), daemon time in ms; nil when absent.
    public static func freshAt(data: JSONValue?) -> Int64? {
        guard case .object(let fields)? = data, case .integer(let at)? = fields["fresh_at"] else { return nil }
        return at
    }

    /// The commands a session runs on a daemon that doesn't answer `commands.list`
    /// (`unsupported`): `/model` for a launched session, by `launch.settings`.
    public static func fallback(launched: Bool) -> [SlashCommand] {
        launched ? [SlashCommand(name: "model", kind: "builtin", run: .settings)] : []
    }
}

/// What a command the daemon ran said (`command.output`): `/context`, `/usage`, `/diff`,
/// `/btw`, Codex's `/review`.
public struct CommandOutput: Sendable, Equatable {
    /// The `session.command` it answers.
    public var commandID: String?
    public var name: String
    /// The command's arguments as they were sent (`/btw`'s question); nil when it had none.
    public var args: String?
    /// Markdown, or what `format` says.
    public var text: String
    /// What `text` is: nil for Markdown, `diff` for a unified diff. One this version
    /// doesn't know is shown as plain text.
    public var format: String?

    public init(commandID: String?, name: String, args: String? = nil, text: String, format: String? = nil) {
        self.commandID = commandID
        self.name = name
        self.args = args
        self.text = text
        self.format = format
    }

    /// Whether `text` is a unified diff (`format: diff`).
    public var isDiff: Bool { format == "diff" }
}
