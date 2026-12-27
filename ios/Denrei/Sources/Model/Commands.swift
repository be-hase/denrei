import DenreiKit
import Foundation

// Slash commands, as the core in Rust has them (docs/spec/07-ios-app.md#composer).

/// A command a session offers.
struct SlashCommand: Equatable, Identifiable, Decodable {
    /// Without `/` or `$`; a plugin's or a nested one's has `:` in it.
    let name: String
    /// How it is written: `/name`, or a Codex skill's `$name`.
    let written: String
    private let tagged: Said?
    private let described: Said
    /// How it runs.
    let run: Run
    /// The app runs it itself, with no message to the Mac: `/copy`, `/export`, `/rename`, `/btw`.
    let isLocal: Bool
    /// Choosing it writes it into the field, for its arguments, rather than running it.
    let takesArguments: Bool
    /// The app or the Mac's denrei runs it at once: it doesn't wait for the turn.
    let runsNow: Bool

    var id: String { name }
    /// Where it comes from, in a word, for the tag at the right of its row.
    var tag: String? { tagged?.text }
    /// What its row says under the name: why it can't run, what the app does with it, or the
    /// command's own description.
    var about: String { described.text }

    enum Run: String, Decodable {
        /// Sent to the agent as an instruction: `prompt.send` with `command`.
        case agent
        /// Run by the daemon: `session.command`.
        case daemon
        /// Changes the launched session's settings: `launch.settings` (`/model`, `/effort`).
        case settings
        /// Ends the session and launches a new one in the same place (`/clear`, Codex's `/new`).
        case newSession = "new_session"
        /// Shown but not offered.
        case none
    }

    private enum CodingKeys: String, CodingKey {
        case name, written, tagged = "tag", described = "about", run, isLocal = "app", takesArguments = "waits", runsNow = "now"
    }
}

/// How getting a session's commands goes.
enum CommandsState: Equatable {
    case notLoaded
    case loading
    case loaded
    /// The Mac is too old to list them: the device's own built-ins only.
    case unsupported
    /// Why they couldn't be got (the list got before, if any, stays).
    case failed(Said)
}

extension CommandsState: Decodable {
    init(from decoder: any Decoder) throws {
        guard let name = try? decoder.singleValueContainer().decode(String.self) else {
            self = .failed(try CoreObject(decoder)("failed"))
            return
        }
        self = switch name {
        case "loading": .loading
        case "loaded": .loaded
        case "unsupported": .unsupported
        default: .notLoaded
        }
    }
}

/// What the composer's text says of commands, while it begins as one does.
struct TypedCommand {
    /// The name being typed, while the text is a command's name and nothing else: the palette is open.
    let query: String?
    /// ...and those that match it.
    let sections: [Section]
    /// The command it names, and what follows that.
    let command: SlashCommand?
    let args: String
    /// What the command takes, while nothing is written after it.
    let hint: String?

    struct Section: Identifiable {
        let id: Int
        let title: String
        let commands: [SlashCommand]
    }

    /// As the core says it, which names the commands by their places among those offered.
    struct Given: Decodable {
        fileprivate let query: String?
        fileprivate let sections: [Titled]
        fileprivate let command: Int?
        fileprivate let args: String
        fileprivate let hint: Said?

        fileprivate struct Titled: Decodable {
            let title: Said
            let commands: [Int]

            init(from decoder: any Decoder) throws {
                var list = try decoder.unkeyedContainer()
                title = try list.decode(Said.self)
                commands = try list.decode([Int].self)
            }
        }
    }

    /// `offered` may be another list for a moment, while a new one comes with what is typed.
    init(_ given: Given, among offered: [SlashCommand]) {
        func command(_ at: Int) -> SlashCommand? { offered.indices.contains(at) ? offered[at] : nil }
        query = given.query
        sections = given.sections.enumerated().map { n, section in
            Section(id: n, title: section.title.text, commands: section.commands.compactMap(command))
        }
        self.command = given.command.flatMap(command)
        args = given.args
        hint = given.hint?.text
    }
}
