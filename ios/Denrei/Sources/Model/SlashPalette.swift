import DenreiKit
import Foundation

/// The `/` palette's logic (docs/spec/07-ios-app.md#composer): what is being typed, the
/// commands that match it in their sections, and what an instruction that names one sends.
enum SlashPalette {
    /// The palette's sections, in this order.
    enum Section: Int, CaseIterable, Identifiable {
        case commands, skills, builtIn
        var id: Int { rawValue }

        var title: String {
            switch self {
            case .commands: String(localized: "Commands")
            case .skills: String(localized: "Skills")
            case .builtIn: String(localized: "Built-in")
            }
        }
    }

    /// What starts a command's name: `/`, and for Codex `$` too, which is how its skills are
    /// named.
    static func sigils(_ agent: Agent) -> Set<Character> { agent == .codex ? ["/", "$"] : ["/"] }

    /// How a command is written for `agent`: `/name`, or a Codex skill's `$name`.
    static func written(_ command: SlashCommand, agent: Agent) -> String {
        let sigil = agent == .codex && command.kind != "builtin" ? "$" : "/"
        return sigil + command.name
    }

    /// The name being typed, while the draft is a command's name and nothing else: it starts
    /// with a sigil and has no space or line yet. Nil otherwise.
    static func query(_ draft: String, agent: Agent) -> String? {
        guard let first = draft.first, sigils(agent).contains(first) else { return nil }
        let rest = draft.dropFirst()
        guard !rest.contains(where: \.isWhitespace) else { return nil }
        return String(rest)
    }

    /// The section a command is listed in.
    static func section(_ command: SlashCommand, agent: Agent) -> Section {
        switch command.kind {
        case "builtin": .builtIn
        case "skill": .skills
        // Codex lists skills only.
        default: agent == .codex ? .skills : .commands
        }
    }

    /// The commands that match `query`, by section: those whose name starts with it first,
    /// then those that have it anywhere in the name, each in the list's order. The
    /// description isn't searched.
    static func sections(_ commands: [SlashCommand], query: String, agent: Agent) -> [(Section, [SlashCommand])] {
        let q = query.lowercased()
        let prefix = commands.filter { q.isEmpty || $0.name.lowercased().hasPrefix(q) }
        let inside = q.isEmpty ? [] : commands.filter {
            let name = $0.name.lowercased()
            return !name.hasPrefix(q) && name.contains(q)
        }
        let matched = prefix + inside
        return Section.allCases.compactMap { section in
            let rows = matched.filter { Self.section($0, agent: agent) == section }
            return rows.isEmpty ? nil : (section, rows)
        }
    }

    /// The command the draft names at its start, and what follows it: `/hello Carol`.
    static func named(_ draft: String, in commands: [SlashCommand], agent: Agent) -> (SlashCommand, String)? {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let first = text.first, sigils(agent).contains(first) else { return nil }
        let rest = text.dropFirst()
        let name = rest.prefix { !$0.isWhitespace }
        guard !name.isEmpty, let command = commands.first(where: { $0.name == name }) else { return nil }
        let args = rest.dropFirst(name.count).trimmingCharacters(in: .whitespacesAndNewlines)
        return (command, args)
    }

    /// The source of the commands the app runs itself, with no message to the Mac.
    static let appSource = "app"

    /// Whether the app runs `command` itself: `/copy`, `/export`, `/rename`.
    static func isLocal(_ command: SlashCommand) -> Bool { command.source == appSource }

    /// The commands the app runs itself, in every session.
    static func appCommands() -> [SlashCommand] {
        [
            SlashCommand(name: "copy", description: String(localized: "Copy the last reply"), kind: "builtin",
                         source: appSource, run: .daemon),
            SlashCommand(name: "export", description: String(localized: "Share the conversation as Markdown"),
                         kind: "builtin", source: appSource, run: .daemon),
            SlashCommand(name: "rename", description: String(localized: "Rename this session"),
                         hint: String(localized: "[name]", comment: "The argument of /rename"), kind: "builtin",
                         source: appSource, run: .daemon),
        ]
    }

    /// `/btw`, which opens the side chat, with the question that follows it.
    static func sideCommand() -> SlashCommand {
        SlashCommand(name: "btw", description: String(localized: "Ask beside the conversation, in Side Chat"),
                     hint: String(localized: "[question]", comment: "The argument of /btw"), kind: "builtin",
                     source: appSource, run: .daemon)
    }

    /// The session's commands with the app's own: a name the app runs itself is listed once,
    /// as the app's. `side`: the Mac answers side questions, so `/btw` is one of them.
    static func merged(_ listed: [SlashCommand], side: Bool = false) -> [SlashCommand] {
        let own = (side ? [sideCommand()] : []) + appCommands()
        return listed.filter { command in !own.contains { $0.name == command.name } } + own
    }

    /// Whether choosing `command` writes it into the field for its arguments rather than
    /// running it: those the agent runs, and `/btw` of a Mac without side chats, which needs
    /// its question.
    static func takesArguments(_ command: SlashCommand) -> Bool {
        command.run == .agent || (command.run == .daemon && command.name == "btw" && !isLocal(command))
    }

    /// Where a command comes from, in a word, for the tag at the right of its row.
    static func tag(_ command: SlashCommand) -> String? {
        guard command.kind != "builtin", let source = command.source else { return nil }
        if source.hasPrefix("plugin:") { return String(source.dropFirst("plugin:".count)) }
        switch source {
        case "project": return String(localized: "Project", comment: "Where a slash command comes from")
        case "user": return String(localized: "User", comment: "Where a slash command comes from")
        case "synced": return String(localized: "Synced", comment: "Where a slash command comes from")
        case "repo": return String(localized: "Repository", comment: "Where a Codex skill comes from")
        case "system": return String(localized: "System", comment: "Where a Codex skill comes from")
        case "admin": return String(localized: "Admin", comment: "Where a Codex skill comes from")
        default: return source
        }
    }

    /// What its row says under the name: why it can't run, what the app does with it, or
    /// the command's own description. `inPlace`: Claude Code takes a new mode without a
    /// restart (the Mac's denrei runs it).
    static func about(_ command: SlashCommand, agent: Agent = .claude, inPlace: Bool = false) -> String {
        switch command.run {
        case .none:
            switch command.why {
            case "launched_only": String(localized: "Only in sessions started from the app")
            case "user_only": String(localized: "Can be run only at the Mac")
            default: String(localized: "Can't be run from here")
            }
        case .settings where command.name == "plan" && agent == .codex:
            String(localized: "Switch to Plan mode from the next turn")
        case .settings where command.name == "plan" && inPlace:
            String(localized: "Switch to Plan mode")
        case .settings where command.name == "plan":
            String(localized: "Switch to Plan mode; Claude Code restarts")
        case .settings: String(localized: "Opens the session's settings")
        case .newSession: String(localized: "Ends this session and starts a new one here")
        default: command.description
        }
    }
}
