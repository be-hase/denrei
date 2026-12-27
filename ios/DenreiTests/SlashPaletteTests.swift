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
        guard case let .output(name, markdown, _, _) = session.items.last?.kind else {
            Issue.record("no output row")
            return
        }
        #expect(name == "context")
        #expect(markdown == "**46k** tokens")
    }

    @Test func theRunningLineGoesWhenTheCommandAnswers() throws {
        let session = try model()
        session.runningNotice("context", "c1")
        session.runningNotice("usage", "c2")
        #expect(session.items.count == 2)
        try session.apply(event(2, #""kind":"command.output","command_id":"c1","name":"context","text":"46k""#), live: true)
        #expect(session.items.count == 2, "the /context line went, its output came")
        // Another device's /usage: this one still runs.
        try session.apply(event(3, #""kind":"command.output","command_id":"c9","name":"usage","text":"theirs""#), live: true)
        #expect(session.items.contains { $0.id == "running-usage-c2" })
        #expect(session.items.first?.id.hasPrefix("running-usage-") == true)
        try session.apply(event(4, #""kind":"notice","level":"warn","code":"command.failed","text":"/usage failed.""#), live: true)
        #expect(session.items.count == 3, "the /usage line went, the failure came")
        #expect(!session.items.contains { $0.id.hasPrefix("running-") })
    }

    /// The answer to `/compact` was lost: sent again, it is the same command to the Mac, which
    /// runs it once.
    @Test func aBuiltInWhoseAnswerWasLostIsSentAgainAsTheSame() throws {
        let session = try model()
        let now = Date.now
        session.draft = "/compact keep the API"
        let first = session.sending(command: "compact", args: "keep the API", now: now)
        #expect(session.draft.isEmpty)
        // Sent twice on purpose: two commands.
        #expect(session.sending(command: "compact", args: "keep the API", now: now) != first)
        session.commandFailed(first, refused: false)
        #expect(session.draft == "/compact keep the API")
        #expect(session.sending(command: "compact", args: "keep the API", now: now + 30) == first)
        // Another one, or much later, is a command of its own.
        #expect(session.sending(command: "compact", args: "keep it short", now: now + 30) != first)
        #expect(session.sending(command: "compact", args: "keep the API", now: now + 601) != first)
        // One the Mac answered for, too.
        let usage = session.sending(command: "usage", args: "", now: now)
        session.commandTaken(usage)
        #expect(session.sending(command: "usage", args: "", now: now) != usage)
        // And one it refused.
        let context = session.sending(command: "context", args: "", now: now)
        session.commandFailed(context, refused: true)
        #expect(session.sending(command: "context", args: "", now: now) != context)
    }

    /// It ran although its answer was lost: its words don't stay to be sent again.
    @Test func aBuiltInSeenToHaveRunLeavesTheComposer() throws {
        let session = try model()
        session.draft = "/compact"
        let id = session.sending(command: "compact", args: "")
        session.commandFailed(id, refused: false)
        #expect(session.draft == "/compact")
        // It may be another device's compaction: sent again, it is the same command.
        try session.apply(event(2, #""kind":"notice","level":"info","code":"command.compacted","text":"Compacted the conversation.""#), live: false)
        #expect(session.draft == "/compact" && session.sending(command: "compact", args: "") == id)
        session.draft = "/diff"
        let diff = session.sending(command: "diff", args: "")
        // Its output came before the wait for the answer was given up.
        try session.apply(event(3, #""kind":"command.output","command_id":"\#(diff)","name":"diff","text":"No changes.""#), live: true)
        session.commandFailed(diff, refused: false)
        #expect(session.draft.isEmpty)
        // Beside another draft, only its own words go.
        session.draft = "/review only the parser"
        let review = session.sending(command: "review", args: "only the parser")
        session.draft = "and then"
        session.commandFailed(review, refused: false)
        #expect(session.draft == "and then /review only the parser")
        try session.apply(event(4, #""kind":"command.output","command_id":"\#(review)","name":"review","args":"only the parser","text":"Fine.""#), live: true)
        #expect(session.draft == "and then")
        // What was written since is the user's, also when it has the same words.
        session.draft = "/review the parser"
        let late = session.sending(command: "review", args: "the parser")
        session.commandFailed(late, refused: false)
        #expect(session.draft == "/review the parser")
        session.draft = "First run /review the parser, then fix it"
        try session.apply(event(5, #""kind":"command.output","command_id":"\#(late)","name":"review","args":"the parser","text":"Fine.""#), live: true)
        #expect(session.draft == "First run /review the parser, then fix it")
    }

    /// `/compact` waits for its turn as an instruction does, and may be dropped without having run:
    /// its words come back, and sent again it is another command.
    @Test func aCompactionThatWasDroppedCanBeSentAgain() throws {
        let session = try model()
        for lost in [false, true] {
            session.draft = "/compact"
            let id = session.sending(command: "compact", args: "")
            if lost { session.commandFailed(id, refused: false) } else { session.commandTaken(id) }
            try session.apply(event(lost ? 3 : 2, #""kind":"prompt.state","command_id":"\#(id)","state":"discarded","reason":"no""#), live: true)
            #expect(session.draft == "/compact" && session.sentCommands.isEmpty)
        }
    }

    /// Another device's command of the same name failed: this one still runs.
    @Test func anotherDevicesFailureLeavesTheCommandSentHere() throws {
        let session = try model()
        let id = session.sending(command: "review", args: "the parser")
        session.commandTaken(id)
        let failed = #""kind":"notice","level":"warn","code":"command.failed","command_id":"theirs","text":"/review failed (no).","detail":{"code":"command_failed","name":"review","reason":{"text":"no"}}"#
        try session.apply(event(2, failed), live: true)
        #expect(session.draft.isEmpty && session.sentCommands.map(\.id) == [id])
    }

    /// What a command was to do isn't lost when it fails later, or while something else is written.
    @Test func theWordsOfABuiltInThatFailsComeBack() throws {
        let session = try model()
        session.draft = "/review only the parser"
        let id = session.sending(command: "review", args: "only the parser")
        session.commandTaken(id)
        let failed = #""kind":"notice","level":"warn","code":"command.failed","text":"/review failed (no).","detail":{"code":"command_failed","name":"review","reason":{"text":"no"}}"#
        try session.apply(event(2, failed), live: true)
        #expect(session.draft == "/review only the parser")
        // Beside another draft, and only when there is more to it than its name.
        let again = session.sending(command: "review", args: "only the parser")
        session.draft = "and then"
        session.commandFailed(again, refused: true)
        #expect(session.draft.contains("and then") && session.draft.contains("/review only the parser"))
        session.draft = "/usage"
        let usage = session.sending(command: "usage", args: "")
        session.draft = "something else"
        session.commandFailed(usage, refused: true)
        #expect(session.draft == "something else")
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

    @Test func noneSetIsTheModelThatReplies() {
        let none = LaunchSettings()
        // Not the catalog's default: the Mac's configuration may name another.
        #expect(Composer.modelLabel(settings: none, agent: .claude, catalog: claude).name
            == String(localized: "Default", comment: "Launch settings"))
        #expect(Composer.modelLabel(settings: none, replying: "claude-fable-5-2", agent: .claude, catalog: claude).name == "Fable 5.2")
        #expect(Composer.modelLabel(settings: LaunchSettings(effort: "high"), replying: "claude-fable-5-2", agent: .claude,
                                    catalog: claude).effort == SettingsDraft.effortName("high"))
        // An alias is no model of the catalog.
        #expect(Composer.modelLabel(settings: LaunchSettings(model: "opus"), replying: "claude-opus-5-5", agent: .claude,
                                    catalog: claude).name == "Opus 5.5")
        // Another model set by its id is what runs next, listed or not.
        #expect(Composer.modelLabel(settings: LaunchSettings(model: "x-1"), replying: "claude-opus-5-5", agent: .claude,
                                    catalog: claude).name == "x-1")
        let first = Composer.modelLabel(settings: LaunchSettings(), agent: .codex, catalog: codex)
        #expect(first.name == "GPT-5.2-Codex")
        #expect(first.effort == SettingsDraft.effortName("medium"))
        // What the Mac says it runs with, Codex too.
        let runs = Composer.modelLabel(settings: none, replying: "gpt-6", effort: "low", agent: .codex, catalog: codex)
        #expect(runs.name == "gpt-6" && runs.effort == SettingsDraft.effortName("low"))
        let chosen = Composer.modelLabel(settings: LaunchSettings(effort: "high"), replying: "claude-opus-5-5", effort: "low",
                                         agent: .claude, catalog: claude)
        #expect(chosen.effort == SettingsDraft.effortName("high"))
    }

    @Test func atTheMacItIsWhatRepliesThere() {
        let set = LaunchSettings(model: "claude-fable-5-2", effort: "high")
        let there = Composer.modelLabel(settings: set, replying: "claude-opus-5-5", atMac: true, agent: .claude, catalog: claude)
        #expect(there.name == "Opus 5.5")
        #expect(there.effort == nil)
        #expect(Composer.modelLabel(settings: set, replying: "claude-opus-5-5", agent: .claude, catalog: claude).name == "Fable 5.2")
        #expect(Composer.modelLabel(settings: set, atMac: true, agent: .claude, catalog: claude).name == "Fable 5.2", "an older Mac")
    }

    @Test func aReplysModelIsFoundWhateverSurroundsItsID() {
        let catalog = [AgentModel(model: "us.anthropic.claude-opus-5-6", name: "Opus 5.6"),
                       AgentModel(model: "claude-sonnet-5-6[1m]", name: "Sonnet 5.6")]
        #expect(AgentModel.name(ofReplying: "claude-opus-5-6", in: catalog) == "Opus 5.6")
        #expect(AgentModel.name(ofReplying: "claude-sonnet-5-6", in: catalog) == "Sonnet 5.6")
        // Not in the catalog, or before it is read.
        for (id, name) in [("claude-opus-5", "Opus 5"), ("claude-opus-5-6", "Opus 5.6"), ("claude-haiku-4-5-20251001", "Haiku 4.5"),
                           ("claude-opus-5-20270101", "Opus 5"), ("claude-opus-5-6[1m]", "Opus 5.6"),
                           ("us.anthropic.claude-sonnet-5-6-v1:0", "Sonnet 5.6"), ("claude-haiku-4-5@20251001", "Haiku 4.5"),
                           ("my-opus-large", "my-opus-large"), ("claude-next", "claude-next")] {
            #expect(AgentModel.name(ofReplying: id, in: []) == name)
        }
    }

    @Test func earlierModelsAreListedApart() {
        let draft = SettingsDraft(agent: .claude, settings: LaunchSettings(model: "claude-opus-5-5"), catalog: [
            AgentModel(model: "claude-opus-5-6", name: "Opus 5.6"),
            AgentModel(model: "claude-opus-5-5", name: "Opus 5.5", isOlder: true),
        ])
        #expect(draft.models(older: false) == ["claude-opus-5-6"])
        #expect(draft.models(older: true) == ["claude-opus-5-5"])
        #expect(draft.model == .named("claude-opus-5-5"))
    }
}

/// The commands the app runs itself, and what they make.
@MainActor
struct AppCommandsTests {
    @Test func theAppsOwnAreListedOnceAndLast() {
        let listed = [SlashCommand(name: "rename", kind: "builtin", run: .none, why: "user_only"),
                      SlashCommand(name: "compact", kind: "builtin", run: .daemon),
                      SlashCommand(name: "plan", kind: "builtin", run: .settings)]
        let merged = SlashPalette.merged(listed)
        #expect(merged.map(\.name) == ["compact", "plan", "copy", "export", "rename"])
        #expect(merged.filter { $0.name == "rename" }.allSatisfy(SlashPalette.isLocal))
        #expect(SlashPalette.merged([]).map(\.name) == ["copy", "export", "rename"])
        #expect(SlashPalette.about(listed[2]) == String(localized: "Switch to Plan mode; Claude Code restarts"))
    }

    @Test func btwWaitsForItsQuestion() {
        #expect(SlashPalette.takesArguments(SlashCommand(name: "btw", kind: "builtin", run: .daemon)))
        #expect(!SlashPalette.takesArguments(SlashCommand(name: "context", kind: "builtin", run: .daemon)))
        // With side chats it is the app's own, listed once, and opens the side chat.
        let listed = [SlashCommand(name: "btw", kind: "builtin", run: .daemon)]
        let merged = SlashPalette.merged(listed, side: true)
        #expect(merged.map(\.name) == ["btw", "copy", "export", "rename"])
        #expect(SlashPalette.isLocal(merged[0]) && !SlashPalette.takesArguments(merged[0]))
        #expect(SlashPalette.merged(listed).first.map(SlashPalette.isLocal) == false)
        #expect(SlashPalette.takesArguments(SlashCommand(name: "review-pr", run: .agent)))
    }

    @Test func aDiffIsSplitByFile() {
        let diff = """
            diff --git a/src/a.ts b/src/a.ts
            --- a/src/a.ts
            +++ b/src/a.ts
            @@ -1 +1 @@
            -x
            +y
            diff --git a/old.txt b/old.txt
            deleted file mode 100644
            --- a/old.txt
            +++ /dev/null
            @@ -1 +0,0 @@
            -gone
            """
        let files = UnifiedDiff.files(diff)
        #expect(files.map(\.path) == ["src/a.ts", "old.txt"])
        #expect(files[1].diff == "@@ -1 +0,0 @@\n-gone")
        #expect(UnifiedDiff.files("--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b").map(\.path) == ["x"])
        // Files with CRLF line ends.
        let crlf = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\r\n+b\r\ndiff --git a/y b/y\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-c\r\n+d\r\n"
        #expect(UnifiedDiff.files(crlf).map(\.path) == ["x", "y"])
    }

    private func model() throws -> SessionModel {
        let json = #"{"t":"welcome","host":{"name":"mac"},"clock":1,"sessions":[{"id":"claude:a","agent":"claude","cwd":"/Users/me/src/shop","surface":"launched","rc":true,"status":"active","turn":"idle","last_seq":1}]}"#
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

    @Test func btwsAnswerIsTitledWithItsQuestionAndDiffIsADiff() throws {
        let session = try model()
        try session.apply(event(2, #""kind":"command.output","command_id":"c1","name":"btw","args":"Is it used elsewhere?","text":"No.""#), live: true)
        try session.apply(event(3, #""kind":"command.output","command_id":"c2","name":"diff","format":"diff","text":"diff --git a/x b/x\n+y""#), live: true)
        try session.apply(event(4, #""kind":"command.output","command_id":"c3","name":"diff","text":"No changes.""#), live: true)
        let kinds = session.items.compactMap { item -> (String?, String?)? in
            if case let .output(_, _, title, format) = item.kind { return (title, format) }
            return nil
        }
        #expect(kinds.map(\.0) == ["Is it used elsewhere?", nil, nil])
        #expect(kinds.map(\.1) == [nil, "diff", nil])
    }

    @Test func copyTakesTheLastReply() throws {
        let session = try model()
        #expect(session.lastReply == nil)
        try session.apply(event(2, #""kind":"message.assistant","final":true,"markdown":"Done.""#), live: true)
        try session.apply(event(3, #""kind":"message.user","origin":"device","text":"more""#), live: true)
        try session.apply(event(4, #""kind":"message.assistant","final":false,"markdown":"Looking…""#), live: true)
        #expect(session.lastReply == "Done.", "a final reply first")
        try session.apply(event(5, #""kind":"message.assistant","final":true,"markdown":"All **set**.""#), live: true)
        #expect(session.lastReply == "All **set**.")
    }

    @Test func exportIsMarkdownOfTheTimeline() throws {
        let session = try model()
        try session.apply(event(2, #""kind":"message.user","origin":"device","text":"Fix the total""#), live: true)
        try session.apply(event(3, #""kind":"tool.started","tool_use_id":"t","name":"Bash","summary":"Bash: npm test","input":{}"#), live: true)
        try session.apply(event(4, #""kind":"tool.finished","tool_use_id":"t","ok":false"#), live: true)
        try session.apply(event(5, #""kind":"notice","level":"info","code":"x","text":"Connected""#), live: true)
        try session.apply(event(6, #""kind":"message.assistant","final":true,"markdown":"Fixed.""#), live: true)
        let text = SessionExport.markdown(title: "shop", agent: .claude, cwd: "/Users/me/src/shop", items: session.items,
                                          at: Date(timeIntervalSince1970: 0))
        #expect(text.hasPrefix("# shop\n\nClaude Code · ~/src/shop · "))
        #expect(text.contains("Fix the total"))
        #expect(text.contains("- `Bash: npm test` (\(String(localized: "failed")))"))
        #expect(text.contains("Fixed."))
        #expect(!text.contains("Connected"), "notices are left out")
        #expect(SessionExport.fileName(title: "a/b: c", at: Date(timeIntervalSince1970: 0)).hasPrefix("a-b- c 1970-01-01"))
    }
}

/// The permission modes offered, and how they are read from `launch.models`.
struct PermissionModesTests {
    @Test func theFixedListsUntilTheMacListsThem() {
        #expect(PermissionModes.offered(.claude, listed: nil) == ["manual", "acceptEdits", "plan", "auto", "dontAsk"])
        #expect(PermissionModes.offered(.codex, listed: nil).isEmpty)
        #expect(PermissionModes.offered(.codex, listed: ["plan", "auto", "manual", "auto", "bypassPermissions", "x"])
            == ["plan", "auto", "manual", "x"], "the Mac's order, once each")
    }

    @Test func codexPlanFromThePalette() {
        let plan = SlashCommand(name: "plan", kind: "builtin", run: .settings)
        #expect(SlashPalette.about(plan, agent: .codex) == String(localized: "Switch to Plan mode from the next turn"))
        #expect(SlashPalette.about(plan) == String(localized: "Switch to Plan mode; Claude Code restarts"))
        // Claude Code in the Mac's denrei switches without a restart.
        #expect(SlashPalette.about(plan, inPlace: true) == String(localized: "Switch to Plan mode"))
    }

    @Test func namesByAgent() {
        #expect(PermissionModes.name("manual", agent: .claude) == String(localized: "Ask", comment: "Claude Code's manual permission mode"))
        #expect(PermissionModes.name("auto", agent: .codex) == String(localized: "Auto-review", comment: "Codex's auto approval mode"))
        #expect(PermissionModes.name("x", agent: .codex) == "x")
        #expect(PermissionModes.defaultOffered(.codex, current: "auto", running: true) == false)
        #expect(PermissionModes.defaultOffered(.codex, current: "auto", running: false))
        #expect(PermissionModes.defaultOffered(.claude, current: "plan", running: true))
    }

    @Test func anOlderMacOffersNoCodexModes() {
        let older: JSONValue = .object(["models": .array([])])
        #expect(PermissionModes.offered(.codex, listed: LaunchSettings.permissionModes(data: older, agent: .codex)).isEmpty)
        #expect(PermissionModes.offered(.claude, listed: LaunchSettings.permissionModes(data: older, agent: .claude)).count == 5)
        let listed: JSONValue = .object(["permission_modes": .array([.string("manual"), .string("plan"), .string("auto")])])
        #expect(PermissionModes.offered(.codex, listed: LaunchSettings.permissionModes(data: listed, agent: .codex))
            == ["manual", "plan", "auto"])
        let draft = SettingsDraft(agent: .codex, settings: LaunchSettings(), catalog: [])
        #expect(draft.modes.isEmpty)
    }

    @Test func codexSendsItsMode() {
        var draft = SettingsDraft(agent: .codex, settings: LaunchSettings(model: "gpt-5.2-codex", effort: "medium", mode: "auto"),
                                  catalog: [AgentModel(model: "gpt-5.2-codex", name: "GPT-5.2-Codex", efforts: ["medium"])],
                                  modes: ["manual", "plan", "auto"])
        #expect(draft.modes == ["manual", "plan", "auto"])
        #expect(draft.settings?.mode == "auto")
        draft.mode = "manual"
        #expect(draft.settings?.mode == "manual")
        #expect(draft.summary.contains(String(localized: "Ask for Approval", comment: "Codex's manual approval mode")))
    }
}
