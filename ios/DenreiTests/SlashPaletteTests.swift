import DenreiKit
import Foundation
import Testing

@testable import Denrei

/// The `/` palette's logic: when it opens, what it lists and in which section, and the
/// command an instruction names.
struct SlashPaletteTests {
    private let claude = [
        SlashCommand(name: "review-pr", kind: "custom", source: "project", run: .agent),
        SlashCommand(name: "lint-fix", kind: "skill", source: "plugin:frontend-tools", run: .agent),
        SlashCommand(name: "compact", kind: "builtin", run: .daemon),
        SlashCommand(name: "model", kind: "builtin", run: .none, why: "launched_only"),
        SlashCommand(name: "release-notes", kind: "custom", source: "user", run: .agent),
    ]

    private func names(_ sections: [(SlashPalette.Section, [SlashCommand])]) -> [String] {
        sections.map { section, rows in "\(section): " + rows.map(\.name).joined(separator: ",") }
    }

    @Test func itOpensWhileOnlyANameIsTyped() {
        #expect(SlashPalette.query("/", agent: .claude) == "")
        #expect(SlashPalette.query("/rev", agent: .claude) == "rev")
        #expect(SlashPalette.query("/review-pr 42", agent: .claude) == nil, "arguments follow")
        #expect(SlashPalette.query("please /rev", agent: .claude) == nil)
        #expect(SlashPalette.query("$cg", agent: .claude) == nil, "Claude Code has no $")
        #expect(SlashPalette.query("$cg", agent: .codex) == "cg")
        #expect(SlashPalette.query("", agent: .claude) == nil)
    }

    @Test func everyCommandBySection() {
        #expect(names(SlashPalette.sections(claude, query: "", agent: .claude)) == [
            "commands: review-pr,release-notes", "skills: lint-fix", "builtIn: compact,model",
        ])
    }

    @Test func namesThatStartWithTheQueryComeFirst() {
        // "re": review-pr and release-notes start with it; lint-fix doesn't have it.
        #expect(names(SlashPalette.sections(claude, query: "re", agent: .claude)) == ["commands: review-pr,release-notes"])
        // "o": model has it inside, after nothing that starts with it.
        #expect(names(SlashPalette.sections(claude, query: "MO", agent: .claude)) == ["builtIn: model"])
        let starts = [SlashCommand(name: "xfix"), SlashCommand(name: "fix")]
        #expect(SlashPalette.sections(starts, query: "fix", agent: .claude).first?.1.map(\.name) == ["fix", "xfix"])
        #expect(SlashPalette.sections(claude, query: "zzz", agent: .claude).isEmpty)
    }

    @Test func codexListsSkillsWithADollar() {
        let codex = [SlashCommand(name: "cgreet", kind: "custom", source: "user", run: .agent),
                     SlashCommand(name: "new", kind: "builtin", run: .newSession)]
        #expect(names(SlashPalette.sections(codex, query: "", agent: .codex)) == ["skills: cgreet", "builtIn: new"])
        #expect(SlashPalette.written(codex[0], agent: .codex) == "$cgreet")
        #expect(SlashPalette.written(codex[1], agent: .codex) == "/new")
        #expect(SlashPalette.written(claude[0], agent: .claude) == "/review-pr")
    }

    @Test func theCommandAnInstructionNames() {
        let named = SlashPalette.named("  /review-pr  42 and 43 ", in: claude, agent: .claude)
        #expect(named?.0.name == "review-pr")
        #expect(named?.1 == "42 and 43")
        #expect(SlashPalette.named("/compact", in: claude, agent: .claude)?.1 == "")
        #expect(SlashPalette.named("/review", in: claude, agent: .claude) == nil, "the whole name")
        #expect(SlashPalette.named("review-pr", in: claude, agent: .claude) == nil)
        let codex = [SlashCommand(name: "cgreet", kind: "custom", source: "user", run: .agent)]
        #expect(SlashPalette.named("$cgreet Frank", in: codex, agent: .codex)?.1 == "Frank")
    }

    @Test func whereItComesFromAndWhyItCantRun() {
        #expect(SlashPalette.tag(claude[1]) == "frontend-tools")
        #expect(SlashPalette.tag(claude[2]) == nil, "built-in")
        #expect(SlashPalette.tag(SlashCommand(name: "x", source: "elsewhere")) == "elsewhere")
        #expect(SlashPalette.about(claude[3]) == String(localized: "Only in sessions started from the app"))
        #expect(SlashPalette.about(SlashCommand(name: "x", run: .none, why: "user_only"))
            == String(localized: "Can be run only at the Mac"))
        #expect(SlashPalette.about(SlashCommand(name: "x", description: "Does x", run: .agent)) == "Does x")
    }
}

/// What a session keeps of its commands, and the timeline rows commands make.
@MainActor
struct SessionCommandsTests {
    private func model() throws -> SessionModel {
        let json = #"{"t":"welcome","host":{"name":"mac"},"clock":1,"sessions":[{"id":"claude:a","agent":"claude","cwd":"/w","surface":"launched","rc":true,"status":"active","turn":"idle","last_seq":1}]}"#
        guard case .welcome(let w) = try ServerMessage(json: Data(json.utf8)), let s = w.sessions.first else {
            throw DenreiError.malformed("welcome")
        }
        return SessionModel(summary: s)
    }

    private func event(_ seq: Int64, _ fields: String) throws -> Event {
        let json = #"{"t":"event","s":"claude:a","seq":\#(seq),"at":100,"# + fields + "}"
        guard case .event(let e) = try ServerMessage(json: Data(json.utf8)) else { throw DenreiError.malformed("event") }
        return e
    }

    @Test func theListIsKeptTenMinutes() throws {
        let session = try model()
        #expect(session.commandsStale)
        session.commandsLoading()
        #expect(session.commandsState == .loading)
        session.commandsLoaded([SlashCommand(name: "hello")])
        #expect(!session.commandsStale)
        session.commandsLoaded([SlashCommand(name: "hello")], at: .now - 601)
        #expect(session.commandsStale)
        session.commandsFailed("no")
        #expect(session.commandsState == .failed("no"))
        #expect(session.commands.map(\.name) == ["hello"], "what was loaded stays")
    }

    @Test func anInstructionKeepsItsCommandAndOutputIsARow() throws {
        let session = try model()
        try session.apply(event(2, #""kind":"message.user","origin":"device","text":"/hello Carol","command":{"name":"hello","args":"Carol"}"#), live: true)
        try session.apply(event(3, #""kind":"command.output","command_id":"c1","name":"context","text":"**46k** tokens""#), live: true)
        #expect(session.items.count == 2)
        #expect(session.items.first?.command == PromptCommand(name: "hello", args: "Carol"))
        guard case let .output(name, markdown) = session.items.last?.kind else {
            Issue.record("no output row")
            return
        }
        #expect(name == "context")
        #expect(markdown == "**46k** tokens")
    }

    @Test func theRunningLineGoesWhenTheCommandAnswers() throws {
        let session = try model()
        session.runningNotice("context")
        session.runningNotice("usage")
        #expect(session.items.count == 2)
        try session.apply(event(2, #""kind":"command.output","command_id":"c1","name":"context","text":"46k""#), live: true)
        #expect(session.items.count == 2, "the /context line went, its output came")
        #expect(session.items.first?.id.hasPrefix("running-usage-") == true)
        try session.apply(event(3, #""kind":"notice","level":"warn","code":"command.failed","text":"/usage failed.""#), live: true)
        #expect(session.items.count == 2, "the /usage line went, the failure came")
        #expect(!session.items.contains { $0.id.hasPrefix("running-") })
    }

    @Test func aRetryOfTheSameCommandIsTheSameAttempt() throws {
        let session = try model()
        let command = PromptCommand(name: "hello", args: "Carol")
        let first = session.promptAttempt(text: "/hello Carol", attachments: [], command: command)
        #expect(first.command == command)
        let again = session.promptAttempt(text: "/hello Carol", attachments: [], command: command)
        #expect(again.commandID == first.commandID)
        let plain = session.promptAttempt(text: "/hello Carol", attachments: [])
        #expect(plain.commandID != first.commandID, "the same text without the command is another instruction")
    }
}

/// What the composer's model chip says.
struct ModelLabelTests {
    private let claude = [
        AgentModel(model: "claude-fable-5-2", name: "Fable 5.2"),
        AgentModel(model: "claude-opus-5-5", name: "Opus 5.5", isDefault: true),
    ]
    private let codex = [
        AgentModel(model: "gpt-5.2-codex", name: "GPT-5.2-Codex", defaultEffort: "medium", efforts: ["medium"]),
    ]

    @Test func theModelSetByItsName() {
        let label = Composer.modelLabel(settings: LaunchSettings(model: "claude-fable-5-2", effort: "high"), agent: .claude,
                                        catalog: claude)
        #expect(label.name == "Fable 5.2")
        #expect(label.effort == SettingsDraft.effortName("high"))
        #expect(Composer.modelLabel(settings: LaunchSettings(model: "x-1"), agent: .claude, catalog: claude).name == "x-1")
    }

    @Test func noneSetIsTheDefaultModel() {
        #expect(Composer.modelLabel(settings: LaunchSettings(), agent: .claude, catalog: claude).name == "Opus 5.5")
        #expect(Composer.modelLabel(settings: LaunchSettings(), agent: .claude, catalog: [claude[0]]).name
            == String(localized: "Default", comment: "Launch settings"), "no model marked")
        let first = Composer.modelLabel(settings: LaunchSettings(), agent: .codex, catalog: codex)
        #expect(first.name == "GPT-5.2-Codex")
        #expect(first.effort == SettingsDraft.effortName("medium"))
    }
}
