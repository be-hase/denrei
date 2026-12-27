import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// The scenarios of `protocol/scenarios`: what a Mac says and what the user does, step by step,
/// and what the app has to show after each. Android's tests run the same ones
/// (`protocol/scenarios/README.md` says how they are written).
///
/// `DENREI_SCENARIOS` names another directory to run, and `DENREI_SCENARIOS_OUT` one to write what
/// came out to, in place of comparing it (`scripts/scenarios.py` sets both).
///
/// One at a time: New Session starts from what the app remembers for every Mac.
@Suite(.serialized) @MainActor
struct ScenarioTests {
    nonisolated static let environment = ProcessInfo.processInfo.environment
    nonisolated static let directory = environment["DENREI_SCENARIOS"].map { URL(fileURLWithPath: $0) }
        ?? URL(fileURLWithPath: #filePath).deletingLastPathComponent().appending(path: "../../protocol/scenarios").standardized
    nonisolated static let names: [String] = ((try? FileManager.default.contentsOfDirectory(atPath: directory.path)) ?? [])
        .filter { $0.hasSuffix(".json") && !$0.hasSuffix(".expected.json") }.map { String($0.dropLast(5)) }.sorted()

    @Test func thereAreScenarios() { #expect(!Self.names.isEmpty) }

    @Test(arguments: names) func shows(_ name: String) async throws {
        let text = try String(contentsOf: Self.directory.appending(path: name + ".json"), encoding: .utf8)
        let run = try ScenarioRun(text)
        let came = try await run.run()
        if let out = Self.environment["DENREI_SCENARIOS_OUT"] {
            try "\(run.taken / .milliseconds(1))".write(
                to: URL(fileURLWithPath: out).appending(path: name + ".ms"), atomically: true, encoding: .utf8)
            try JSONEncoder().encode(came).write(to: URL(fileURLWithPath: out).appending(path: name + ".json"))
            return
        }
        let file = Self.directory.appending(path: name + ".expected.json")
        let expected = try JSONDecoder().decode([JSONValue].self, from: Data(contentsOf: file))
        #expect(came.count == expected.count)
        for (n, (was, now)) in zip(expected, came).enumerated() where was != now {
            // The first step that differs: the rest follow from it.
            guard case .object(let a) = was, case .object(let b) = now else {
                Issue.record("step \(n + 1) isn't written as changes")
                break
            }
            for key in Set(a.keys).union(b.keys).sorted() where a[key] != b[key] {
                Issue.record("step \(n + 1), \(key): expected \(Self.show(a[key])), got \(Self.show(b[key]))")
            }
            break
        }
    }

    private static func show(_ value: JSONValue?) -> String { value?.prettyJSON ?? "no change" }
}

/// One scenario, played on a Mac's connection that has no channel.
@MainActor
final class ScenarioRun {
    private struct Failed: Error, CustomStringConvertible { var description: String }

    private let hosts = FakeHosts()
    var host: HostConnection { hosts.connection }
    private let steps: [JSONValue]
    /// What is shown is read after every step, or after every so many of a long one.
    private let every: Int
    /// The ids made here have names in a scenario, `{{c1}}`: those a step gives, or numbers.
    private var ids: [String: String] = [:]
    private var names: [String: String] = [:]
    private var attempts: [String: (session: String, attempt: SessionModel.UnansweredPrompt)] = [:]
    /// The ids the scenario itself has: they stay as they are.
    private let written: Set<String>
    private var shown: [String: JSONValue] = [:]
    /// What was sent, in order, as the Mac gets it: its `id`s are `{{q1}}`, `{{q2}}` and so on.
    private var sent: [JSONValue] = []
    /// The ids of what was sent, but for those a step answered as `{{unanswered}}`.
    private var unanswered: [String] = []
    /// What came of what the app asked, by the name its step gave it.
    private var answers: [String: JSONValue] = [:]
    private var tasks: [String: BackgroundTasks] = [:]
    /// New Session, while it is open, and the launch it closed with.
    private var form: NewSessionForm?
    private var opened: String?
    private var resume: ResumeForm?
    /// The composer of the session on screen, and the slash commands it had the app run.
    private var composer: Composing?
    private var performed: [String] = []
    /// The tool calls whose details show, and the folds that are open, by their session.
    private var open: [String: Set<String>] = [:]
    private var looks: [Task<Void, Never>] = []
    /// The list its screen last loaded.
    private var listing: (form: NewSessionForm, generation: Int)?
    /// The settings of a session, or of its resumption, while they are open.
    private var settings: (session: SessionModel, draft: SettingsDraft)?
    /// Something was asked: what comes of a step comes a little later.
    private var asks = false
    /// How long the steps took, without reading what is shown.
    private(set) var taken = Duration.zero

    init(_ text: String) throws {
        guard case .object(let o) = try JSONDecoder().decode(JSONValue.self, from: Data(text.utf8)), case .array(let steps)? = o["steps"]
        else { throw Failed(description: "no steps") }
        self.steps = steps
        every = if case .integer(let n)? = o["every"] { Int(n) } else { 1 }
        written = Set(text.matches(of: Self.uuid).map { String($0.output) })
        // As an app just installed: the agent and the settings last launched with aren't known.
        for key in ["newSessionAgent", "launchSettings.claude", "launchSettings.codex"] { UserDefaults.standard.removeObject(forKey: key) }
        host.demoChannel = { [weak self] in self?.goes($0) }
    }

    func run() async throws -> [JSONValue] {
        var out: [JSONValue] = []
        for (n, step) in steps.enumerated() {
            taken += try ContinuousClock().measure { try take(step) }
            await settle()
            await loadForm()
            followSettings()
            if let composer { composer.answered(waiting: composer.session.unansweredPrompts) }
            guard (n + 1) % every == 0 || n == steps.count - 1 else { continue }
            out.append(.object(changes()))
        }
        // Nothing waits for an answer any more.
        host.demoDisconnected()
        await settle()
        return out
    }

    /// Plays every step, with `then` after each.
    func play(then: (Int, [String: JSONValue]) async throws -> Void) async throws {
        for (n, step) in steps.enumerated() {
            let filled = filled(step)
            try take(step)
            await settle()
            await loadForm()
            if case .object(let o) = filled { try await then(n + 1, o) }
        }
    }

    // MARK: What is sent

    private func goes(_ data: Data) {
        guard case .object(var o)? = try? JSONDecoder().decode(JSONValue.self, from: data) else { return }
        let n = "q\(sent.count + 1)"
        if case .string(let id)? = o["id"] {
            name(id, n)
            unanswered.append(id)
        }
        if case .string(let id)? = o["command_id"] {
            name(id, n + ".command")
            o["command_id"] = .string(said(id))
        }
        if case .integer(let at)? = o["sent_at"] { o["sent_at"] = said(Date(timeIntervalSince1970: Double(at) / 1000)) }
        o["id"] = nil
        sent.append(.object(o.mapValues(said)))
    }

    /// `value` with ids as a scenario names them.
    private func said(_ value: JSONValue) -> JSONValue {
        switch value {
        case .string(let s): .string(said(s))
        case .array(let list): .array(list.map(said))
        case .object(let o): .object(o.mapValues(said))
        default: value
        }
    }

    /// Does what waits its turn on the main actor, which is where all of the app's own is.
    private func settle() async {
        guard asks else { return }
        // Until nothing more came of it for a while: each turn lets everything else have one.
        var quiet = 0, seen = (sent.count, answers.count)
        while quiet < 50 {
            await Task.yield()
            quiet += 1
            if seen != (sent.count, answers.count) { (quiet, seen) = (0, (sent.count, answers.count)) }
        }
    }

    /// New Session's screen loads its list as it opens, and whenever that is to be another. It hands over
    /// the catalogs as they come.
    private func loadForm() async {
        while let form, listing?.form !== form || listing?.generation != form.generation {
            listing = (form, form.generation)
            Task { await form.load(more: false) }
            await settle()
        }
        form?.use(host.models)
        resume?.use()
    }

    /// The sheet of a session's settings takes what changes meanwhile.
    private func followSettings() {
        guard var (session, draft) = settings else { return }
        draft.use(host.models[draft.agent] ?? draft.catalog)
        draft.listedModes = host.permissionModes[draft.agent] ?? draft.listedModes
        draft.use(defaultsOf: host, path: session.summary.cwd)
        if let current = draft.current {
            if session.summary.launchSettings != current { draft.follow(session.summary.launchSettings, from: current) }
            draft.runs = session.summary.launchRuns
        }
        settings = (session, draft)
    }

    /// Runs `ask`, and keeps what came of it as `name`. `kind`: the launch command it is, for why it failed.
    private func ask(_ name: String, for kind: LaunchRefusal.Kind? = nil, _ ask: @escaping @MainActor () async throws -> JSONValue?) {
        asks = true
        Task {
            do {
                answers[name] = try await ask() ?? .string("done")
            } catch {
                answers[name] = .object(["failed": .string(kind.map { LaunchRefusal.text(error, for: $0) } ?? error.userText)])
            }
        }
    }

    // MARK: Ids and times

    nonisolated(unsafe) private static let uuid = /[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}/

    private func name(_ real: String, _ name: String) {
        guard names[real] == nil else { return }
        names[real] = name
        ids[name] = real
    }

    /// An id as a scenario names it.
    private func said(_ id: String) -> String {
        id.replacing(Self.uuid) { match in
            let real = String(match.output)
            if written.contains(real) { return real }
            if names[real] == nil { name(real, "\(names.count + 1)") }
            return "{{\(names[real]!)}}"
        }
    }

    /// The time of an event, or that it was just now, by this device's clock.
    private func said(_ date: Date) -> JSONValue {
        abs(date.timeIntervalSinceNow) < 600 ? .string("now") : .integer(date.unixMilliseconds)
    }

    /// `value` with the names of ids, and `{{now}}`, filled in.
    private func filled(_ value: JSONValue) -> JSONValue {
        switch value {
        case .string("{{now}}"): .integer(Date.now.unixMilliseconds)
        case .string("{{unanswered}}"): .string(unanswered.popLast() ?? "none")
        case .string(let s) where s.contains("{{"):
            .string(ids.reduce(s) { $0.replacingOccurrences(of: "{{\($1.key)}}", with: $1.value) })
        case .array(let list): .array(list.map(filled))
        case .object(let o): .object(o.mapValues(filled))
        default: value
        }
    }

    // MARK: Steps

    private func take(_ step: JSONValue) throws {
        guard case .object(let o) = filled(step) else { throw Failed(description: "a step is an object") }
        if let message = o["mac"] {
            // One given as text goes as it is written, to the last digit.
            let raw: Data = if case .string(let raw) = message { Data(raw.utf8) } else { try JSONEncoder().encode(message) }
            host.demo([raw])
            return
        }
        func text(_ key: String) -> String? { if case .string(let s)? = o[key] { s } else { nil } }
        func need(_ key: String) throws -> String {
            guard let s = text(key) else { throw Failed(description: "no \(key) in \(o)") }
            return s
        }
        func session() throws -> SessionModel {
            guard let model = host.sessions[try need("s")] else { throw Failed(description: "no session in \(o)") }
            return model
        }
        func attempt() throws -> (SessionModel, SessionModel.UnansweredPrompt) {
            guard let sent = attempts[try need("as")], let model = host.sessions[sent.session] else { throw Failed(description: "nothing sent as \(o)") }
            return (model, sent.attempt)
        }
        let on = o["on"] == .bool(true)
        switch try need("do") {
        case "write": try session().draft = need("text")
        case "send":
            // Send was tapped, and the channel took it.
            let model = try session()
            var attachments: [String] = []
            if case .array(let list)? = o["attachments"] {
                attachments = list.compactMap { if case .string(let s) = $0 { s } else { nil } }
            }
            let command = text("command").map { PromptCommand(name: $0, args: text("args") ?? "") }
            let sent = try model.promptAttempt(text: need("text"), attachments: attachments, command: command)
            name(sent.commandID, try need("as"))
            attempts[try need("as")] = (model.id, sent)
            model.promptHanded(sent, draft: text("draft"))
        case "answered":
            let (model, sent) = try attempt()
            model.promptSettled(sent)
        case "refused":
            let (model, sent) = try attempt()
            model.promptSettled(sent)
            model.promptRefused(sent)
        case "lost":
            let (model, sent) = try attempt()
            model.promptUnanswered(sent, draft: text("draft") ?? "")
        case "cancel": try session().cancelBegan(need("id"))
        case "cancel_answered": try session().cancelAnswered(need("id"))
        case "send_again":
            let model = try session(), id = try need("id")
            if let row = model.items.last(where: { $0.commandID == id }) { model.requestResend(row) }
            if let request = model.resendRequest { model.resending(request) }
        case "conversation_title": try session().conversationTitle = text("text")
        case "command": name(try session().sending(command: need("name"), args: text("args") ?? ""), try need("as"))
        case "command_runs": try session().runningNotice(need("name"), need("id"))
        case "command_taken": try session().commandTaken(need("id"))
        case "command_failed": try session().commandFailed(need("id"), refused: on)
        // `on`: the Mac is too old to list them.
        case "commands" where on:
            let model = try session()
            model.commandsLoaded(SlashCommand.fallback(launched: model.summary.surface == .launched), unsupported: true)
        case "commands": try session().commandsLoaded(SlashCommand.list(data: o["data"]))
        case "commands_failed": try session().commandsFailed(need("why"))
        case "settings_answered": try session().settingsAnswered(text("text").map { MacText($0, detail: o["detail"]) })
        case "side_shown": try session().side.shown = on
        case "side_unread": try session().side.openUnread()
        case "side_write": try session().side.draft = need("text")
        case "side_add": try session().side.addToDraft(need("text"))
        case "side_ask":
            let asked = try session().side.begin(need("text"))
            name(asked.id, try need("as"))
            name(asked.side, try need("as") + ".side")
        case "side_failed": try session().side.failed(need("id"), need("why"))
        case "side_remove": try session().side.remove(need("id"))
        case "side_clear": _ = try session().side.clear()
        case "side_cleared": try session().side.cleared(need("side"))
        case "side_not_cleared": _ = try session().side.notCleared(need("side"))
        case "launch_taken":
            // The answer to a launch of this device's.
            host.acceptedLaunch(
                try Launch(id: need("launch"), agent: Agent(rawValue: need("agent")), path: need("path"), state: .starting), resent: on)
        case "launch_change": host.change(failed: try need("launch"))
        case "failure_seen": host.sawFailure(try need("launch"))
        case "dismiss":
            guard case .integer(let n)? = o["notice"] else { throw Failed(description: "no notice in \(o)") }
            host.dismissNotice(n)
        case "disconnect":
            asks = true
            host.demoDisconnected()
        case "tell":
            // Something a tap sends, as it is.
            guard let op = try op(o) else { answers[try need("as")] = Self.notThere; break }
            ask(try need("as"), for: try kind(o)) { [host] in try await host.send(op).message.map { .string($0.userText) } }
        case "load_commands":
            let model = try session()
            ask(try need("as")) { [host] in await host.loadCommands(model); return nil }
        case "load_models":
            let agent = Agent(rawValue: try need("agent"))
            ask(try need("as")) { [host, self] in
                await host.loadModels(agent)
                return self.object([
                    "models": self.list((host.models[agent] ?? []).map { m in
                        self.object([
                            "model": .string(m.model), "name": .string(m.name), "efforts": self.list(m.efforts.map(JSONValue.string)),
                            "effort": self.text(m.defaultEffort), "default": self.flag(m.isDefault), "older": self.flag(m.isOlder),
                        ])
                    }),
                    "modes": self.list((host.permissionModes[agent] ?? []).map(JSONValue.string)), "resumes": self.flag(host.resumeAgents.contains(agent)),
                    "cannot_resume": self.flag(host.cannotResume(agent)),
                ])
            }
        case "load_defaults":
            let agent = Agent(rawValue: try need("agent")), path = o["path"].flatMap { if case .string(let p) = $0 { p } else { nil } }
            ask(try need("as")) { [host, self] in
                await host.loadDefaults(agent, path: path)
                return host.defaults(agent, path: path).map { self.object(["model": self.text($0.model), "effort": self.text($0.effort), "mode": self.text($0.mode)]) }
            }
        case "settings_open":
            // Model and Effort.
            let model = try session(), now = model.summary.launchSettings
            settings = (model, SettingsDraft(agent: model.summary.agent, settings: now, current: now, catalog: host.models[model.summary.agent] ?? [],
                                             modes: host.permissionModes[model.summary.agent]))
        case "settings_pick": if settings != nil { pick(Fields(o: o), in: &settings!.draft) }
        case "settings_close": settings = nil
        case "opens":
            guard case .array(let ids)? = o["ids"] else { throw Failed(description: "no ids in \(o)") }
            open[try session().id] = Set(ids.compactMap { if case .string(let id) = $0 { id } else { nil } })
        case "side_send":
            let model = try session(), text = try need("text")
            asks = true
            host.ask(text, beside: model)
        case "side_stop":
            let model = try session()
            ask(try need("as")) { [host] in try await host.stopAsking(beside: model); return nil }
        case "side_end":
            let model = try session()
            ask(try need("as")) { [host] in try await host.clearSideChat(of: model); return nil }
        case "launch":
            let request = try launchRequest(o)
            ask(try need("as")) { [host] in .string(try await host.launch(request)) }
        case "tasks":
            let tasks = tasks(of: try session())
            ask(try need("as")) { await tasks.load(); return nil }
        case "task_output":
            let tasks = tasks(of: try session())
            guard let task = task(try need("id"), in: tasks) else { answers[try need("as")] = Self.notThere; break }
            ask(try need("as")) { [self] in
                switch await tasks.read(task) {
                case .output(let o):
                    self.object(["text": .string(o.text), "truncated": self.flag(o.truncated), "binary": self.flag(o.binary), "state": .string(o.state.rawValue)])
                case .notKept: .string("none")
                case .failed: .string("failed")
                }
            }
        case "task_log":
            let tasks = tasks(of: try session())
            let part: BackgroundTasks.LogPart = switch o["part"] {
            case .string("earlier"): .earlier
            case .string("latest"): .latest
            default: .new
            }
            guard let task = task(try need("id"), in: tasks) else { answers[try need("as")] = Self.notThere; break }
            ask(try need("as")) {
                switch await tasks.readLog(task, part) {
                case .read(let state): .string("read, " + state.rawValue)
                case .none: .string("none")
                case .failed: .string("failed")
                }
            }
        case "tasks_stop":
            let tasks = tasks(of: try session())
            // Those named, or what Stop All ends.
            let some = o["ids"] == nil ? tasks.stoppable : Fields(o: o).texts("ids").compactMap { task($0, in: tasks) }
            ask(try need("as")) { await tasks.stop(some).map(JSONValue.string) }
        case "task_cancel":
            let tasks = tasks(of: try session())
            guard let task = task(try need("id"), in: tasks) else { answers[try need("as")] = Self.notThere; break }
            ask(try need("as")) { [self] in
                let (said, problem) = await tasks.cancel(task)
                return self.object(["said": self.text(said?.userText), "problem": self.text(problem)])
            }
        case "compose_open":
            let new = Composing(session: try session(), host: host)
            new.perform = { [weak self] in self?.performed.append(($0.name + " " + $1).trimmingCharacters(in: .whitespaces)) }
            composer?.revoke()
            composer = new
        case let step where step.hasPrefix("compose_"): if let composer { try take(compose: step, Fields(o: o), in: composer) }
        case let step where step.hasPrefix("form_"): try take(form: step, Fields(o: o))
        case "resume_open":
            asks = true
            // One sheet at a time.
            guard resume == nil, form == nil else { return }
            let new = ResumeForm(host: host, session: try session())
            new.opens = { [weak self] id in
                self?.opened = id
                // As its screen does when it goes.
                self?.looks.forEach { $0.cancel() }
                self?.resume = nil
            }
            resume = new
        case let step where step.hasPrefix("resume_"): if let resume { try take(resume: step, Fields(o: o), in: resume) }
        case let other: throw Failed(description: "unknown step \(other)")
        }
    }

    /// What is done in the composer of the session on screen.
    private func take(compose step: String, _ f: Fields, in composer: Composing) throws {
        switch step {
        case "compose_close":
            composer.revoke()
            self.composer = nil
        case "compose_send":
            asks = true
            composer.submit()
        case "compose_again":
            asks = true
            let model = composer.session, id = try f.need("id")
            if let row = model.items.last(where: { $0.commandID == id }) { model.requestResend(row) }
            if let request = model.resendRequest { composer.resend(request) }
        case "compose_image": if !composer.sending { composer.session.images.keep(f.texts("ids"), from: host.host.id) }
        case "compose_listen": if !composer.sending { composer.dictationBegan() }
        case "compose_said":
            guard !composer.sending else { return }
            asks = true
            let front = f.on("front")
            composer.eligible = { front }
            composer.take(try f.need("text"), sendIfSure: f.on("send"), sure: true)
        case let other: throw Failed(description: "unknown step \(other)")
        }
    }

    private func seen(_ composer: Composing) -> [String: JSONValue?] {
        [
            "of": .string(composer.session.id), "sending": flag(composer.sending), "error": text(composer.error),
            "note": composer.error == nil ? text(composer.note) : nil, "queues": flag(composer.queues), "placeholder": .string(composer.placeholder),
            "can_send": flag(composer.canSend), "palette": flag(composer.paletteQuery != nil),
        ]
    }

    /// What is done in the Resume sheet. When it looks at the Mac is up to its screen, and so a step here.
    private func take(resume step: String, _ f: Fields, in form: ResumeForm) throws {
        switch step {
        case "resume_close":
            guard !form.sending else { return }
            looks.forEach { $0.cancel() }
            resume = nil
        case "resume_settings": if !form.sending, !form.keepsItsSettings { pick(f, in: &form.draft) }
        case "resume_look": looks.append(Task { await form.checkAtMac() })
        case "resume_start":
            guard form.ready, !form.sending, form.asking == nil else { return }
            if form.opened != nil { form.start(taking: nil) } else { form.start() }
        case "resume_take_over":
            guard let hold = form.asking?.hold else { return }
            form.asking = nil
            form.start(taking: TakeOver(hold: hold, interrupt: f.on("interrupt"), whenIdle: !f.on("interrupt")))
        case "resume_not_taken": form.asking = nil
        case "resume_read": form.error = nil
        case let other: throw Failed(description: "unknown step \(other)")
        }
    }

    private func seen(_ form: ResumeForm) -> [String: JSONValue?] {
        (form.keepsItsSettings ? [:] : seen(form.draft)).merging([
            "keeps_settings": flag(form.keepsItsSettings), "reads": form.opened.map { .string(AtMac.label($0)) },
            "says": { if case .said(let note)? = form.note { .string(note) } else { nil } }(), "ready": flag(form.ready), "sending": flag(form.sending),
            "asks": form.asking.map { .string(AtMac.label($0)) }, "alert": text(form.error),
        ]) { $1 }
    }

    /// What is done in New Session. When its past conversations load is up to its screen, and so a step here.
    private func take(form step: String, _ f: Fields) throws {
        asks = true
        if step == "form_open" {
            guard form == nil, resume == nil else { return }
            let new = NewSessionForm(host: host)
            new.opens = { [weak self, weak new] id in
                self?.opened = id
                self?.form = nil
                // The sheet is gone.
                Task { new?.closed(locked: false) }
            }
            form = new
            new.takeDraft()
            return
        }
        guard let form, Self.can(step, in: form, waits: host.unansweredLaunch != nil) else { return }
        // What becomes of the conversation at the Mac is asked over the form: Cancel comes before anything else in it.
        if !["form_take_over", "form_settled", "form_connected", "form_history"].contains(step) { form.asking = nil }
        switch step {
        case "form_close":
            self.form = nil
            form.closed(locked: f.on("locked"))
        case "form_agent": form.pick(agent: Agent(rawValue: try f.need("agent")))
        case "form_search": form.search(try f.need("text"))
        case "form_more": Task { await form.load(more: true) }
        case "form_reload": form.reload()
        case "form_pick": form.candidates.first { $0.path == f.text("path") }.map(form.pick)
        case "form_worktree": form.worktree = f.on("on")
        case "form_write": form.prompt = try f.need("text")
        // As uploaded for an earlier request: this device has no copy.
        case "form_image": form.images.keep(f.texts("ids"), from: host.host.id)
        case "form_settings":
            var draft = form.draft
            pick(f, in: &draft)
            form.draft = draft
        case "form_history": Task { await form.loadHistory(more: f.on("on")) }
        case "form_conversation": form.conversation.pick(form.conversation.list.conversations.first { $0.id == f.text("id") })
        case "form_change": form.change()
        case "form_as_it_was": form.sendAsItWas()
        case "form_launch": if form.ready { form.launch() }
        case "form_take_over":
            guard let hold = form.asking?.hold else { return }
            form.asking = nil
            form.launch(taking: TakeOver(hold: hold, interrupt: f.on("interrupt"), whenIdle: !f.on("interrupt")))
        case "form_settled": form.showSettled()
        case "form_read": form.alerted.map(form.acknowledge)
        case "form_connected": form.connected()
        case let other: throw Failed(description: "unknown step \(other)")
        }
    }

    /// What the screen has disabled, or doesn't show, does nothing.
    private static func can(_ step: String, in form: NewSessionForm, waits: Bool) -> Bool {
        switch step {
        case "form_close": !form.launching
        case "form_agent", "form_search", "form_pick", "form_worktree", "form_write", "form_settings", "form_conversation", "form_image": !form.locked
        case "form_more": form.cursor != nil && !form.loading
        case "form_change": waits && !form.launching && !form.editing
        case "form_as_it_was": waits && !form.launching && form.editing
        default: true
        }
    }

    private func pick(_ f: Fields, in draft: inout SettingsDraft) {
        if let model = f.text("model") {
            draft.pick(draft.models.contains(model) ? .named(model) : .other)
            if draft.model == .other { draft.otherModel = model }
        }
        // Tapped where it is shown already, nothing changes.
        if let effort = f.text("effort"), effort != draft.shownEffort { draft.effort = effort }
        if let mode = f.text("mode") { draft.mode = mode }
    }

    /// The pickers: what they show, and what is sent of it.
    private func seen(_ d: SettingsDraft) -> [String: JSONValue?] {
        let shown: String? = switch d.shownModel {
        case .standard: nil
        case .named(let name): d.modelName(name)
        case .other: "Other: " + d.otherModel
        }
        return [
            "model": text(d.settings?.model), "effort": text(d.settings?.effort), "mode": text(d.settings?.mode), "settings_wrong": flag(d.settings == nil),
            "models": list((d.models(older: false) + d.models(older: true).map { "earlier " + $0 }).map(JSONValue.string)),
            "efforts": list(d.efforts.map { .string(d.effortLabel($0)) }), "modes": list(d.modes.map(JSONValue.string)),
            "shown_model": text(shown), "shown_effort": text(d.shownEffort), "shown_mode": text(d.shownMode),
            "default": list([d.modelDefaultListed ? "model" : nil, d.effortDefaultListed ? "effort" : nil, d.modeDefaultListed ? "mode" : nil].compactMap { $0 }.map(JSONValue.string)),
            "settings": .string(d.summary), "changed": flag(d.current != nil && d.changed),
        ]
    }

    private func seen(_ form: NewSessionForm) -> [String: JSONValue?] {
        let conversation = form.conversation
        return seen(form.draft).merging([
            "agent": .string(form.agent.rawValue), "query": form.query.isEmpty ? nil : .string(form.query),
            "directories": list(form.candidates.map { .string($0.path + ($0.git ? " git" : "")) }), "more": flag(form.cursor != nil),
            "loading": flag(form.loading), "load_error": text(form.loadError), "reloaded": text(form.reloaded),
            "picked": text(form.selected?.path), "worktree": flag(form.worktree), "prompt": form.prompt.isEmpty ? nil : .string(form.prompt),
            "images": list(form.images.chips.map { .string($0.uploadedID ?? "new") }),
            "shows_conversations": flag(form.showsHistory),
            "conversations": list(conversation.list.conversations.map { c in
                object(["id": .string(c.id), "title": text(c.title), "updated": c.updated.map(said), "available": flag(c.available),
                        "mac": c.mac.map { .string(AtMac.label($0)) }])
            }),
            "conversations_more": flag(conversation.list.cursor != nil), "conversations_loading": flag(conversation.loading),
            "conversations_error": text(conversation.error), "conversation": text(conversation.picked?.id),
            "conversation_title": text(conversation.picked?.title), "written": flag(form.written), "reads": flag(form.reads),
            "ready": flag(form.ready), "locked": flag(form.locked), "editing": flag(form.editing), "launching": flag(form.launching),
            "asks": form.asking.map { .string(AtMac.label($0)) }, "alert": text(form.alerted?.text),
        ]) { $1 }
    }

    private func tasks(of model: SessionModel) -> BackgroundTasks {
        if let known = tasks[model.id] { return known }
        let new = BackgroundTasks(host: host, session: model)
        tasks[model.id] = new
        return new
    }

    private func task(_ id: String, in tasks: BackgroundTasks) -> SessionTask? { tasks.tasks.first { $0.id == id } }

    /// What comes of a tap on what isn't shown.
    private static let notThere = JSONValue.string("not there")

    private struct Fields {
        let o: [String: JSONValue]
        func text(_ key: String) -> String? { if case .string(let s)? = o[key] { s } else { nil } }
        func on(_ key: String) -> Bool { o[key] == .bool(true) }
        func texts(_ key: String) -> [String] {
            if case .array(let list)? = o[key] { list.compactMap { if case .string(let s) = $0 { s } else { nil } } } else { [] }
        }
        func need(_ key: String) throws -> String {
            guard let s = text(key) else { throw Failed(description: "no \(key) in \(o)") }
            return s
        }
        var settings: LaunchSettings { LaunchSettings(model: text("model"), effort: text("effort"), mode: text("mode")) }
        var takeOver: TakeOver? { text("hold").map { TakeOver(hold: $0, interrupt: on("interrupt"), whenIdle: on("when_idle")) } }
    }

    private func launchRequest(_ o: [String: JSONValue]) throws -> LaunchRequest {
        let f = Fields(o: o), path = try f.need("path")
        return LaunchRequest(
            agent: Agent(rawValue: try f.need("agent")),
            candidate: LaunchCandidate(name: URL(fileURLWithPath: path).lastPathComponent, path: path, lastUsed: 0, git: true),
            worktree: f.on("worktree"), prompt: f.text("text") ?? "", attachments: f.texts("attachments"), settings: f.settings,
            resume: f.text("resume"), takeOver: f.takeOver, copy: f.on("copy"), read: f.on("read"), draft: f.text("draft"))
    }

    /// The launch command whose refusals the answer to one reads as.
    private func kind(_ o: [String: JSONValue]) throws -> LaunchRefusal.Kind? {
        switch Fields(o: o).text("for") {
        case nil: nil
        case "candidates": .candidates
        case "start": .start
        case "end": .end
        case "settings": .settings
        case "resume": .resume
        case let other?: throw Failed(description: "no launch command \(other)")
        }
    }

    /// What a tap in session `s` sends, by the name of its command.
    private func op(_ o: [String: JSONValue]) throws -> Command.Op? {
        let f = Fields(o: o), s = try f.need("s")
        guard let model = host.sessions[s] else { throw Failed(description: "no session in \(o)") }
        switch try f.need("op") {
        case "prompt.send":
            return .promptSend(session: s, text: try f.need("text"), attachments: f.texts("attachments"),
                               command: f.text("command").map { PromptCommand(name: $0, args: f.text("args") ?? "") })
        case "prompt.cancel": return .promptCancel(session: s, prompt: try f.need("id"))
        case "approval.decide":
            guard let approval = model.approval else { return nil }
            return .approvalDecide(session: s, n: approval.n, decision: Decision(rawValue: try f.need("decision")), reason: f.text("reason"),
                                   digest: approval.digest)
        case "turn.stop": return model.stop
        case "session.rename": return .sessionRename(session: s, label: try f.need("text"))
        case "session.rc_off": return .sessionRcOff(session: s)
        case "session.end": return host.endCommand(session: s)
        case "session.unarchive": return .sessionUnarchive(session: s)
        case "session.command": return .sessionCommand(session: s, name: try f.need("name"), args: f.text("args"))
        case "session.take_over":
            guard let how = f.takeOver else { throw Failed(description: "no hold in \(o)") }
            return .sessionTakeOver(session: s, how, cancel: f.on("cancel"))
        case "launch.settings":
            return .launchSettings(session: s, settings: f.settings, keep: Set(f.texts("keep").compactMap(LaunchSettings.Name.init)))
        case let other: throw Failed(description: "no tap sends \(other)")
        }
    }

    // MARK: What is shown

    /// What changed since the last time. Of a list, only what follows the part that stayed.
    private func changes() -> [String: JSONValue] {
        let now = seen()
        var out: [String: JSONValue] = [:]
        for key in Set(shown.keys).union(now.keys) where shown[key] != now[key] {
            if case .array(let was)? = shown[key], case .array(let list)? = now[key] {
                let same = zip(was, list).prefix { $0 == $1 }.count
                out[key] = .object(["keep": .integer(Int64(same)), "then": .array(Array(list[same...]))])
            } else {
                out[key] = now[key] ?? .null
            }
        }
        shown = now
        return out
    }

    private func seen() -> [String: JSONValue] {
        var out: [String: JSONValue] = [:]
        out["mac"] = .string(host.hostName)
        out["offline"] = flag(host.state != .online)
        out["sent"] = list(sent)
        for (key, value) in form.map(seen) ?? [:] { out["form " + key] = value }
        for (key, value) in resume.map(seen) ?? [:] { out["resume " + key] = value }
        for (key, value) in composer.map(seen) ?? [:] { out["composer " + key] = value }
        out["performed"] = list(performed.map(JSONValue.string))
        for (key, value) in settings.map({ seen($0.draft) }) ?? [:] { out["settings " + key] = value }
        out["opened"] = text(opened)
        out["unanswered"] = host.unansweredLaunch.map { u in
            object(["command": .string(said(u.commandID)), "agent": .string(u.request.agent.rawValue), "path": .string(u.request.candidate.path),
                    "prompt": .string(u.request.prompt)])
        }
        out["change_request"] = flag(host.changeRequest)
        for (name, answer) in answers { out["answer " + name] = said(answer) }
        for (section, key) in [(SessionSection.needsYou, "needs_you"), (.running, "running"), (.idle, "idle"), (.ended, "ended")] {
            let list = host.sessions(in: section)
            if !list.isEmpty { out["list." + key] = .array(list.map { .string($0.id) }) }
        }
        for launch in host.launches.values {
            out["launch " + launch.id] = object([
                "agent": .string(launch.agent.rawValue), "path": .string(launch.path), "worktree": flag(launch.worktree),
                "device": launch.device.isEmpty ? nil : .string(launch.device), "state": .string(launch.state.rawValue), "session": text(launch.session), "why": text(launch.reason?.userText),
                "hint": text(launch.attachHint), "failure_unseen": flag(host.unseenFailures.contains(launch.id)),
                "stop_failed": flag(host.stopFailures.contains(launch.id)),
            ])
        }
        let notices = host.hostNotices.map {
            object(["id": .integer($0.id), "level": .string($0.level.rawValue), "text": .string($0.text), "launch": text($0.launch)])
        }
        if !notices.isEmpty { out["notices"] = .array(notices) }
        // What End Sessions lists, and what it asks of all of them, and of the first.
        let ends = EndSessionsView.items(host)
        if !ends.isEmpty {
            // How titles are sorted is up to the phone.
            let each = ends.sorted { EndSessionsView.key($0.target).dropFirst(2) < EndSessionsView.key($1.target).dropFirst(2) }
            out["ends"] = .array(each.map {
                let ends: JSONValue = switch $0.target {
                case .launch(let id): .object(["launch": .string(id)])
                case .session(let id): .object(["s": .string(id)])
                }
                return object([
                    "sends": ends, "title": .string($0.title), "detail": .string($0.detail), "asks": flag($0.asks),
                    "stays": flag($0.staysAtMac), "queued": flag($0.queued), "scheduled": flag($0.scheduled),
                ])
            })
            out["ends_say"] = .string(EndSessionsView.endMessage(ends, in: host))
            out["ends_first_says"] = .string(EndSessionsView.endMessage([each[0]], in: host))
        }
        for id in host.sessions.keys.sorted() {
            for (key, value) in session(host.sessions[id]!) { out[id + " " + key] = value }
        }
        return out
    }

    private func session(_ m: SessionModel) -> [String: JSONValue] {
        var o: [String: JSONValue?] = [:]
        o["title"] = .string(m.title)
        o["directory"] = .string(m.directory)
        o["worktree"] = text(SessionModel.worktreeName(of: m.summary.cwd))
        o["status"] = .string(m.summary.status.rawValue)
        o["turn"] = .string(m.summary.turn.rawValue)
        o["rc"] = flag(m.summary.rc)
        if m.hasSettings {
            let s = m.summary
            let chip = Composer.modelLabel(settings: s.launchSettings, replying: s.launchModel, effort: s.launchRuns.effort, atMac: s.launchHeld == "mac",
                                           agent: s.agent, catalog: host.models[s.agent] ?? [])
            o["chip"] = .string([chip.name, chip.effort].compactMap { $0 }.joined(separator: " "))
            o["mode"] = text(s.launchSettings.mode ?? s.launchRuns.mode)
        }
        o["activity"] = text(m.activity?.text)
        o["activity_spoken"] = text(m.activity?.spoken)
        o["activity_since"] = m.activitySince.map(said)
        o["turn_runs"] = flag(m.turnRuns)
        o["turn_stopped"] = flag(m.turnStopped)
        o["tool_shown_last"] = flag(m.toolShownLast)
        o["stoppable"] = flag(m.stoppable)
        o["stops_at_mac"] = flag(m.stopsAtMac)
        if m.stoppable, case .turnStop(_, let gen) = m.stop { o["stop_gen"] = gen.map(JSONValue.integer) }
        o["catching_up"] = flag(m.catchingUp)
        o["approval"] = m.approval.map { a in
            // Of a key given twice, it is up to the parser which value stays.
            object([
                "n": .integer(a.n), "tool": .string(a.tool), "summary": .string(a.summary), "input": a.exactNumbers ? a.input : nil, "command": text(a.command),
                "cwd": text(a.cwd), "options": .array(a.options.map { .string($0.rawValue) }), "digest": text(a.digest),
                "displayable": flag(a.displayable), "rules_partial": flag(a.sessionRulesPartial),
                "rules_say": list(SessionRules.lines(a.sessionRules).map(JSONValue.string)), "rules_known": flag(SessionRules.allKnown(a.sessionRules)),
                "session_exact": flag(SessionRules.allKnown(a.sessionRules) && !a.sessionRulesPartial && a.exactNumbers),
                "diff": text(a.diff), "diff_partial": flag(a.diffPartial), "exact": flag(a.exactNumbers),
                "answerable": flag(m.canAnswer(a)),
            ])
        }
        o["draft"] = m.draft.isEmpty ? nil : .string(m.draft)
        o["draft_images"] = list(m.images.chips.map { .string($0.uploadedID ?? "new") })
        o["pending"] = list(m.pending.map { p in
            object([
                "id": .string(said(p.commandID)), "text": .string(p.text), "images": count(p.images), "delivery": .string(p.delivery.text),
                "command": self.command(p.command), "failures": count(p.failures), "partial": flag(p.partial), "queued": flag(p.isQueued),
                "cancelling": flag(m.cancelling.contains(p.commandID)),
            ])
        })
        o["cancels"] = flag(m.cancelsPrompts)
        o["unanswered"] = list(m.unansweredPrompts.map { .string(said($0.commandID)) })
        o["dropped"] = list(attempts.sorted { $0.key < $1.key }.filter { m.dropped($0.value.attempt.commandID) }.map { .string($0.key) })
        o["reply_live"] = m.latestReply.map { .string($0.id) }
        o["last_reply"] = text(m.lastReply)
        o["last_line"] = text(m.lastLine)
        o["seq"] = .integer(m.lastSeq)
        o["last_activity"] = m.lastActivity == .distantPast ? nil : said(m.lastActivity)
        o["images"] = list(m.imageIDs.map(JSONValue.string))
        o["palette"] = list(m.paletteCommands.map { .string($0.name + " " + $0.run.rawValue) })
        o["palette_state"] = switch m.commandsState {
        case .notLoaded: nil
        case .loading: .string("loading")
        case .loaded: .string("loaded")
        case .unsupported: .string("unsupported")
        case .failed(let why): .string("failed: " + why)
        }
        // What the draft names, and what the palette lists while a name is typed.
        let agent = m.summary.agent
        if m.summary.status != .closed, let query = SlashPalette.query(m.draft, agent: agent) {
            o["typing"] = .string(query)
            let anytime = m.takesSettingsAnytime
            o["suggests"] = list(SlashPalette.sections(m.paletteCommands, query: query, agent: agent).flatMap { section, commands in
                commands.map { c in
                    let tag = SlashPalette.tag(c).map { " [\($0)]" } ?? ""
                    let about = SlashPalette.about(c, agent: agent, inPlace: anytime)
                    return .string("\(section.title): \(SlashPalette.written(c, agent: agent))\(tag) \(about)")
                }
            })
        }
        if let (command, args) = SlashPalette.named(m.draft, in: m.paletteCommands, agent: agent) {
            o["names"] = object([
                "command": .string(command.name), "args": args.isEmpty ? nil : .string(args), "app": flag(SlashPalette.isLocal(command)),
                "waits": flag(SlashPalette.takesArguments(command)), "now": flag([.daemon, .settings, .newSession].contains(command.run)),
                "hint": command.run != .none && args.isEmpty && command.hint != "" ? text(command.hint) : nil,
                "sends": command.run == .agent ? .string(PromptCommand(name: command.name, args: args).text(for: agent)) : nil,
            ])
        }
        // What a device may do with it, and what it is told of that.
        o["at_mac"] = m.atMac.map { .string(AtMac.label($0)) }
        o["open_at_mac"] = flag(m.openAtMac)
        o["elsewhere"] = m.elsewhere.map { .string(AtMac.label($0)) }
        o["archived"] = flag(m.archived)
        o["endable"] = flag(m.endable(in: host))
        o["disconnectable"] = flag(m.disconnectable)
        o["resumable"] = flag(m.resumable(in: host))
        o["stays_at_mac"] = flag(m.staysAtMac(in: host))
        o["end_asks"] = flag(m.endAsks(in: host))
        o["end_says"] = m.endable(in: host) ? .string(m.endMessage(in: host)) : nil
        o["disconnect_says"] = m.disconnectable ? .string(m.disconnectMessage(in: host)) : nil
        o["ended_says"] = m.summary.section == .ended ? .string(m.endedText(in: host)) : nil
        o["settings_blocked"] = m.hasSettings ? text(m.settingsBlocked(in: host)) : nil
        o["has_settings"] = flag(m.hasSettings)
        o["command_at_mac"] = text(m.commandAtMac(in: host))
        let fresh = m.fresh(in: host)
        o["fresh"] = .string(fresh.path + (fresh.worktree ? " worktree" : ""))
        o["side"] = list(m.side.exchanges.map { e in
            var out: [String: JSONValue?] = ["id": .string(said(e.id)), "side": .string(said(e.side)), "question": .string(e.question)]
            switch e.state {
            case .sending: out["state"] = .string("sending")
            case .asking(let so): out["state"] = .string("asking"); out["text"] = text(so)
            case .answered(let answer): out["state"] = .string("answered"); out["text"] = .string(answer)
            case .failed(let why): out["state"] = .string("failed"); out["text"] = .string(why)
            case .stopped: out["state"] = .string("stopped")
            }
            return object(out)
        })
        if let tasks = tasks[m.id] {
            o["tasks"] = list(tasks.tasks.map { t in task(t, tasks) })
            o["tasks_unsupported"] = flag(tasks.unsupported)
            o["tasks_ending"] = list(tasks.ending.sorted().map(JSONValue.string))
            o["logs_unsupported"] = flag(tasks.logsUnsupported)
            for (id, log) in tasks.logs {
                o["log " + id] = list(log.parts.map { part in
                    switch part {
                    case .prompt(let id, let text): object(["id": .string(id), "told": .string(text)])
                    case .entry(let e): entry(e)
                    }
                })
                o["log_rows " + id] = list(SubagentLog.rows(log.items[...], last: log.items.last?.id).map { row($0, m) })
                o["log_earlier " + id] = flag(log.earlier)
            }
        }
        o["side_offered"] = flag(m.side.offered)
        o["side_unread"] = flag(m.side.unread)
        o["side_draft"] = m.side.draft.isEmpty ? nil : .string(m.side.draft)
        o["side_clearing"] = text(m.side.clearing.map(said))
        o["rows"] = list(m.items.map { row($0, m) })
        o["layout"] = list(TimelineEntry.layout(m.items, running: m.turnRuns, open: open[m.id] ?? []).map(entry))
        return o.compactMapValues { $0 }
    }

    /// Where it says when, the time itself: how a time is written is up to the phone.
    private func task(_ t: SessionTask, _ tasks: BackgroundTasks) -> JSONValue {
        object([
            "id": .string(t.id), "name": .string(t.name), "kind": .string(t.kindText), "state": .string(t.stateText), "command": text(t.command),
            "by": text(t.byText), "ran": t.state == .running ? nil : text(t.elapsed(at: .now)), "work": text(t.workText), "can_stop": flag(t.canStop),
            "ended": t.endedAt.map(said), "next": t.nextAt.map(said), "recurring": flag(t.recurring), "goes_with": count(tasks.together(with: t)),
            "in": .string(tasks.running.contains(t) ? "running" : tasks.scheduled.contains(t) ? "scheduled" : "finished"),
            "stop_all": flag(tasks.stoppable.contains(t)), "agent_asked": flag(t.cancel == .ask),
        ])
    }

    private func row(_ item: TimelineItem, _ m: SessionModel) -> JSONValue {
        var o: [String: JSONValue?] = ["id": .string(said(item.id)), "at": said(item.at)]
        switch item.kind {
        case .user(let text, let origin, let attachments):
            o["user"] = .string(text)
            o["device"] = flag(origin == .device)
            o["attachments"] = list(attachments.map { .string($0.id) })
            o["command"] = command(item.command)
            o["delivery"] = self.text(m.delivery(of: item)?.text)
            o["failure"] = item.commandID.flatMap { m.failures[$0] }.map { f in
                object([
                    "why": self.text(f.reason), "count": count(f.count), "images": count(f.images), "partial": flag(f.partial),
                    "resendable": flag(f.resendable),
                ])
            }
        case .assistant(let markdown, let final):
            o["assistant"] = .string(markdown)
            o["final"] = flag(final)
            o["files"] = item.files.map { f in
                .array([.integer(f.seq)] + f.files.map {
                    .string("\($0.path) \($0.kind == .page ? "page" : "image") \($0.bytes)")
                })
            }
        case .tool(let tool):
            o["tool"] = .string(tool.name)
            o["about"] = .string(tool.about(under: m.summary.cwd))
            o["input"] = tool.input == .null ? nil : tool.input
            o["diff"] = text(tool.diff.map { MacText($0, detail: tool.diffDetail).userText })
            o["state"] = .string(tool.denied ? "denied" : tool.untold ? "untold" : tool.ok.map { $0 ? "ok" : "failed" } ?? "running")
            o["excerpt"] = text(tool.excerpt)
            o["image"] = text(tool.image?.id)
        case .notice(let text, let level):
            o["notice"] = .string(text)
            o["level"] = .string(level.rawValue)
            if let detail = m.noticeDetails[item.id], let card = NoticeCard(detail: detail, item: item) {
                o["card"] = object(["title": .string(card.title), "next": .string(card.next), "hint": self.text(card.hint)])
            }
        case .output(let name, let markdown, let title, let format):
            o["output"] = .string(name)
            o["text"] = .string(markdown)
            o["title"] = text(title)
            o["format"] = text(format)
        }
        return object(o)
    }

    private func entry(_ entry: TimelineEntry) -> JSONValue {
        func ids(_ items: [TimelineItem]) -> String { items.map { said($0.id) }.joined(separator: ",") }
        return switch entry {
        case .item(let item): .string("row " + said(item.id))
        case .notice(let item, let times): .string("notice \(said(item.id)) x\(times)")
        case .tools(let items): .string("tools " + ids(items))
        case .folded(let f):
            .string("fold \(said(f.id)): \(ids(f.items)), \(f.tools) tools, \(f.files) files +\(f.added) -\(f.removed), "
                + "\(f.failed) failed, \(f.denied) denied")
        }
    }

    // What is absent, off or empty isn't said.
    private func object(_ o: [String: JSONValue?]) -> JSONValue { .object(o.compactMapValues { $0 }) }
    private func text(_ s: String?) -> JSONValue? { s.map(JSONValue.string) }
    private func flag(_ on: Bool) -> JSONValue? { on ? .bool(true) : nil }
    private func count(_ n: Int) -> JSONValue? { n == 0 ? nil : .integer(Int64(n)) }
    private func list(_ l: [JSONValue]) -> JSONValue? { l.isEmpty ? nil : .array(l) }
    private func command(_ c: PromptCommand?) -> JSONValue? { c.map { .string($0.args.isEmpty ? $0.name : $0.name + " " + $0.args) } }
}
