import DenreiKit
import Foundation
import Testing

@testable import Denrei

/// What a session keeps of its commands, and the timeline rows commands make.
@MainActor
struct SessionCommandsTests {
    private func model(_ cwd: String = "/w") throws -> SessionModel {
        try .told(#"{"id":"claude:a","agent":"claude","cwd":"\#(cwd)","surface":"launched","rc":true,"status":"active","turn":"idle","last_seq":1}"#)
    }

    private func event(_ seq: Int64, _ fields: String) -> String {
        #"{"t":"event","s":"claude:a","seq":\#(seq),"at":100,"# + fields + "}"
    }

    @Test func theListStaysWhenItCantBeLoadedAgain() throws {
        let session = try model()
        #expect(session.commandsState == .notLoaded && session.loadsCommands(old: true))
        #expect(session.commandsState == .loading && !session.loadsCommands(old: false), "it is on its way")
        session.commandsListed(.object(["commands": .array([.object(["name": .string("hello"), "run": .string("agent")])])]))
        #expect(!session.loadsCommands(old: true) && session.loadsCommands(old: false))
        session.commandsFailed(.plain("no"))
        guard case .failed(let why) = session.commandsState else { Issue.record("not failed"); return }
        #expect(why.text == "no" && session.commands.contains { $0.name == "hello" }, "what was loaded stays")
    }

    @Test func anInstructionKeepsItsCommandAndOutputIsARow() throws {
        let session = try model()
        session.apply(event(2, #""kind":"message.user","origin":"device","text":"/hello Carol","command":{"name":"hello","args":"Carol"}"#), live: true)
        session.apply(event(3, #""kind":"command.output","command_id":"c1","name":"context","text":"**46k** tokens""#), live: true)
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
        session.apply(event(2, #""kind":"command.output","command_id":"c1","name":"context","text":"46k""#), live: true)
        #expect(session.items.count == 2, "the /context line went, its output came")
        // Another device's /usage: this one still runs.
        session.apply(event(3, #""kind":"command.output","command_id":"c9","name":"usage","text":"theirs""#), live: true)
        #expect(session.items.contains { $0.id == "running-usage-c2" })
        #expect(session.items.first?.id.hasPrefix("running-usage-") == true)
        session.apply(event(4, #""kind":"notice","level":"warn","code":"command.failed","text":"/usage failed.""#), live: true)
        #expect(session.items.count == 3, "the /usage line went, the failure came")
        #expect(!session.items.contains { $0.id.hasPrefix("running-") })
    }

    /// The answer to `/compact` was lost: sent again, it is the same command to the Mac, which
    /// runs it once. (Not much later: the core's own tests have the time.)
    @Test func aBuiltInWhoseAnswerWasLostIsSentAgainAsTheSame() throws {
        let session = try model()
        session.draft = "/compact keep the API"
        let first = session.sending(command: "compact", args: "keep the API")
        #expect(session.draft.isEmpty)
        // Sent twice on purpose: two commands.
        #expect(session.sending(command: "compact", args: "keep the API") != first)
        session.commandFailed(first, refused: false)
        #expect(session.draft == "/compact keep the API")
        // Another one is a command of its own.
        #expect(session.sending(command: "compact", args: "keep it short") != first)
        #expect(session.sending(command: "compact", args: "keep the API") == first)
        // One the Mac answered for, too.
        let usage = session.sending(command: "usage", args: "")
        session.commandTaken(usage)
        #expect(session.sending(command: "usage", args: "") != usage)
        // And one it refused.
        let context = session.sending(command: "context", args: "")
        session.commandFailed(context, refused: true)
        #expect(session.sending(command: "context", args: "") != context)
    }

    /// It ran although its answer was lost: its words don't stay to be sent again.
    @Test func aBuiltInSeenToHaveRunLeavesTheComposer() throws {
        let session = try model()
        session.draft = "/compact"
        let id = session.sending(command: "compact", args: "")
        session.commandFailed(id, refused: false)
        #expect(session.draft == "/compact")
        // It may be another device's compaction: sent again, it is the same command.
        session.apply(event(2, #""kind":"notice","level":"info","code":"command.compacted","text":"Compacted the conversation.""#), live: false)
        #expect(session.draft == "/compact" && session.sending(command: "compact", args: "") == id)
        session.draft = "/diff"
        let diff = session.sending(command: "diff", args: "")
        // Its output came before the wait for the answer was given up.
        session.apply(event(3, #""kind":"command.output","command_id":"\#(diff)","name":"diff","text":"No changes.""#), live: true)
        session.commandFailed(diff, refused: false)
        #expect(session.draft.isEmpty)
        // Beside another draft, only its own words go.
        session.draft = "/review only the parser"
        let review = session.sending(command: "review", args: "only the parser")
        session.draft = "and then"
        session.commandFailed(review, refused: false)
        #expect(session.draft == "and then /review only the parser")
        session.apply(event(4, #""kind":"command.output","command_id":"\#(review)","name":"review","args":"only the parser","text":"Fine.""#), live: true)
        #expect(session.draft == "and then")
        // What was written since is the user's, also when it has the same words.
        session.draft = "/review the parser"
        let late = session.sending(command: "review", args: "the parser")
        session.commandFailed(late, refused: false)
        #expect(session.draft == "/review the parser")
        session.draft = "First run /review the parser, then fix it"
        session.apply(event(5, #""kind":"command.output","command_id":"\#(late)","name":"review","args":"the parser","text":"Fine.""#), live: true)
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
            session.apply(event(lost ? 3 : 2, #""kind":"prompt.state","command_id":"\#(id)","state":"discarded","reason":"no""#), live: true)
            #expect(session.draft == "/compact")
        }
    }

    /// Another device's command of the same name failed: this one still runs.
    @Test func anotherDevicesFailureLeavesTheCommandSentHere() throws {
        let session = try model()
        let id = session.sending(command: "review", args: "the parser")
        session.commandTaken(id)
        let failed = #""kind":"notice","level":"warn","code":"command.failed","command_id":"theirs","text":"/review failed (no).","detail":{"code":"command_failed","name":"review","reason":{"text":"no"}}"#
        session.apply(event(2, failed), live: true)
        #expect(session.draft.isEmpty)
    }

    /// What a command was to do isn't lost when it fails later, or while something else is written.
    @Test func theWordsOfABuiltInThatFailsComeBack() throws {
        let session = try model()
        session.draft = "/review only the parser"
        let id = session.sending(command: "review", args: "only the parser")
        session.commandTaken(id)
        let failed = #""kind":"notice","level":"warn","code":"command.failed","text":"/review failed (no).","detail":{"code":"command_failed","name":"review","reason":{"text":"no"}}"#
        session.apply(event(2, failed), live: true)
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
        let first = try #require(session.promptAttempt(text: "/hello Carol", attachments: [], command: command))
        #expect(first.command == command)
        let again = try #require(session.promptAttempt(text: "/hello Carol", attachments: [], command: command))
        #expect(again.commandID == first.commandID)
        let plain = try #require(session.promptAttempt(text: "/hello Carol", attachments: []))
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

    private func label(
        _ settings: LaunchSettings, replying: String? = nil, effort: String? = nil, atMac: Bool = false, agent: Agent, catalog: [AgentModel]
    ) -> ModelLabel {
        .of(settings, replying: replying, running: effort, atMac: atMac, agent: agent, catalog: catalog)
    }

    private func effort(_ id: String) -> String? {
        SettingsDraft(agent: .claude, catalog: [AgentModel(model: "m", name: "M", efforts: [id], isDefault: true)]).shown.efforts
            .first { $0.id == id }?.name
    }

    @Test func theModelSetByItsName() {
        let of = self.label(LaunchSettings(model: "claude-fable-5-2", effort: "high"), agent: .claude,
                            catalog: claude)
        #expect(of.name == "Fable 5.2")
        #expect(of.effort == effort("high"))
        #expect(self.label(LaunchSettings(model: "x-1"), agent: .claude, catalog: claude).name == "x-1")
    }

    @Test func noneSetIsTheModelThatReplies() {
        let none = LaunchSettings()
        // Not the catalog's default: the Mac's configuration may name another.
        #expect(self.label(none, agent: .claude, catalog: claude).name
            == String(localized: "Default", comment: "Launch settings"))
        #expect(self.label(none, replying: "claude-fable-5-2", agent: .claude, catalog: claude).name == "Fable 5.2")
        #expect(self.label(LaunchSettings(effort: "high"), replying: "claude-fable-5-2", agent: .claude,
                                    catalog: claude).effort == effort("high"))
        // An alias is no model of the catalog.
        #expect(self.label(LaunchSettings(model: "opus"), replying: "claude-opus-5-5", agent: .claude,
                                    catalog: claude).name == "Opus 5.5")
        // Another model set by its id is what runs next, listed or not.
        #expect(self.label(LaunchSettings(model: "x-1"), replying: "claude-opus-5-5", agent: .claude,
                                    catalog: claude).name == "x-1")
        let first = self.label(LaunchSettings(), agent: .codex, catalog: codex)
        #expect(first.name == "GPT-5.2-Codex")
        #expect(first.effort == effort("medium"))
        // What the Mac says it runs with, Codex too.
        let runs = self.label(none, replying: "gpt-6", effort: "low", agent: .codex, catalog: codex)
        #expect(runs.name == "gpt-6" && runs.effort == effort("low"))
        let chosen = self.label(LaunchSettings(effort: "high"), replying: "claude-opus-5-5", effort: "low",
                                         agent: .claude, catalog: claude)
        #expect(chosen.effort == effort("high"))
    }

    @Test func atTheMacItIsWhatRepliesThere() {
        let set = LaunchSettings(model: "claude-fable-5-2", effort: "high")
        let there = self.label(set, replying: "claude-opus-5-5", atMac: true, agent: .claude, catalog: claude)
        #expect(there.name == "Opus 5.5")
        #expect(there.effort == nil)
        #expect(self.label(set, replying: "claude-opus-5-5", agent: .claude, catalog: claude).name == "Fable 5.2")
        #expect(self.label(set, atMac: true, agent: .claude, catalog: claude).name == "Fable 5.2", "an older Mac")
    }

    @Test func earlierModelsAreListedApart() {
        let draft = SettingsDraft(agent: .claude, settings: LaunchSettings(model: "claude-opus-5-5"), catalog: [
            AgentModel(model: "claude-opus-5-6", name: "Opus 5.6"),
            AgentModel(model: "claude-opus-5-5", name: "Opus 5.5", isOlder: true),
        ])
        #expect(draft.shown.models.compactMap(\.id) == ["claude-opus-5-6"])
        #expect(draft.shown.older.compactMap(\.id) == ["claude-opus-5-5"])
        #expect(draft.model == .named("claude-opus-5-5"))
    }
}

/// The commands the app runs itself, and what they make.
@MainActor
struct AppCommandsTests {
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

    private func model(_ cwd: String = "/Users/me/src/shop") throws -> SessionModel {
        try .told(#"{"id":"claude:a","agent":"claude","cwd":"\#(cwd)","surface":"launched","rc":true,"status":"active","turn":"idle","last_seq":1}"#)
    }

    private func event(_ seq: Int64, _ fields: String) -> String {
        #"{"t":"event","s":"claude:a","seq":\#(seq),"at":100,"# + fields + "}"
    }

    @Test func btwsAnswerIsTitledWithItsQuestionAndDiffIsADiff() throws {
        let session = try model()
        session.apply(event(2, #""kind":"command.output","command_id":"c1","name":"btw","args":"Is it used elsewhere?","text":"No.""#), live: true)
        session.apply(event(3, #""kind":"command.output","command_id":"c2","name":"diff","format":"diff","text":"diff --git a/x b/x\n+y""#), live: true)
        session.apply(event(4, #""kind":"command.output","command_id":"c3","name":"diff","text":"No changes.""#), live: true)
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
        session.apply(event(2, #""kind":"message.assistant","final":true,"markdown":"Done.""#), live: true)
        session.apply(event(3, #""kind":"message.user","origin":"device","text":"more""#), live: true)
        session.apply(event(4, #""kind":"message.assistant","final":false,"markdown":"Looking…""#), live: true)
        #expect(session.lastReply == "Done.", "a final reply first")
        session.apply(event(5, #""kind":"message.assistant","final":true,"markdown":"All **set**.""#), live: true)
        #expect(session.lastReply == "All **set**.")
    }

    @Test func exportIsMarkdownOfTheTimeline() throws {
        let session = try model()
        session.apply(event(2, #""kind":"message.user","origin":"device","text":"Fix the total""#), live: true)
        session.apply(event(3, #""kind":"tool.started","tool_use_id":"t","name":"Bash","summary":"Bash: npm test","input":{}"#), live: true)
        session.apply(event(4, #""kind":"tool.finished","tool_use_id":"t","ok":false"#), live: true)
        session.apply(event(5, #""kind":"notice","level":"info","code":"x","text":"Connected""#), live: true)
        session.apply(event(6, #""kind":"message.assistant","final":true,"markdown":"Fixed.""#), live: true)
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

/// The permission modes offered.
struct PermissionModesTests {
    private func offered(_ agent: Agent, _ listed: [String]?, current: String? = nil, unsaid: Bool = false) -> [String?] {
        PermissionModes.offered(agent, listed: listed, current: current, unsaid: unsaid).map(\.id)
    }

    @Test func theFixedListsUntilTheMacListsThem() {
        #expect(offered(.claude, nil, current: "plan") == ["manual", "acceptEdits", "plan", "auto", "dontAsk"])
        #expect(offered(.codex, nil, current: "auto") == ["auto"], "the one it has")
        #expect(offered(.codex, ["plan", "auto", "manual", "auto", "bypassPermissions", "x"], current: "auto")
            == ["plan", "auto", "manual", "x"], "the Mac's order, once each")
    }

    @Test func namesByAgent() {
        func name(_ mode: String, _ agent: Agent) -> String { PermissionModes.pick(mode, agent: agent).name }
        #expect(name("manual", .claude) == String(localized: "Ask", comment: "Claude Code's manual permission mode"))
        #expect(name("auto", .codex) == String(localized: "Auto-review", comment: "Codex's auto approval mode"))
        #expect(name("x", .codex) == "x")
    }

    /// Codex can't be taken back to its default while it runs.
    @Test func theDefaultIsOfferedWhereItCanBeTaken() {
        #expect(!offered(.codex, ["auto"], current: "auto", unsaid: true).contains(nil))
        #expect(offered(.claude, ["plan"], current: "plan", unsaid: true).contains(nil))
        #expect(offered(.claude, ["plan"]).contains(nil))
    }

    @Test func anOlderMacOffersNoCodexModes() {
        let older: JSONValue = .object(["models": .array([])])
        #expect(AgentCatalog.said(older, agent: .codex)?.modes == [])
        #expect(AgentCatalog.said(older, agent: .claude)?.modes.count == 5)
        let listed: JSONValue = .object(["permission_modes": .array([.string("manual"), .string("plan"), .string("auto")])])
        #expect(AgentCatalog.said(listed, agent: .codex)?.modes == ["manual", "plan", "auto"])
        #expect(!SettingsDraft(agent: .codex).shown.hasModes)
    }

    @Test func codexSendsItsMode() {
        var draft = SettingsDraft(agent: .codex, settings: LaunchSettings(model: "gpt-5.2-codex", effort: "medium", mode: "auto"),
                                  catalog: [AgentModel(model: "gpt-5.2-codex", name: "GPT-5.2-Codex", efforts: ["medium"])],
                                  modes: ["manual", "plan", "auto"])
        #expect(draft.shown.modes.compactMap(\.id) == ["manual", "plan", "auto"])
        #expect(draft.shown.settings?.mode == "auto")
        draft.mode = "manual"
        #expect(draft.shown.settings?.mode == "manual")
        #expect(draft.shown.summary.contains(String(localized: "Ask for Approval", comment: "Codex's manual approval mode")))
    }
}
