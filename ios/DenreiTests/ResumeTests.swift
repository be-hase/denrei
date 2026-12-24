@testable import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// Resuming a conversation: when it is offered, what is sent, and how refusals read.
@MainActor
struct ResumeTests {
    private func session(_ fields: String) throws -> SessionModel {
        let json = #"{"t":"welcome","host":{"name":"mac"},"clock":1,"sessions":[{"cwd":"/w/app","turn":"idle","last_seq":1,"#
            + fields + "}]}"
        guard case .welcome(let w) = try ServerMessage(json: Data(json.utf8)), let s = w.sessions.first else {
            throw DenreiError.malformed("welcome")
        }
        return SessionModel(summary: s)
    }

    @Test func offeredForEndedSessionsTheMacResumes() throws {
        let host = FakeHosts().connection
        let closed = try session(#""id":"claude:6f1e","agent":"claude","surface":"terminal","rc":false,"status":"closed""#)
        #expect(closed.conversationID == "6f1e")
        // Not until the Mac says it resumes the agent's conversations.
        #expect(!closed.resumable(in: host))
        host.resumeAgents = [.claude]
        #expect(closed.resumable(in: host))
        // Not used from here any more, and maybe still open at the Mac: the sheet says so.
        let disconnected = try session(#""id":"claude:6f1e","agent":"claude","surface":"terminal","rc":false,"status":"active""#)
        #expect(disconnected.resumable(in: host) && disconnected.maybeOpenAtMac && !closed.maybeOpenAtMac)
        // Not ended: not.
        #expect(try !session(#""id":"claude:6f1e","agent":"claude","surface":"terminal","rc":true,"status":"active""#)
            .resumable(in: host))
        // Another agent's, or one the Mac doesn't resume: not.
        #expect(try !session(#""id":"codex:019b","agent":"codex","surface":"terminal","rc":false,"status":"closed""#)
            .resumable(in: host))
        #expect(try session(#""id":"x:1","agent":"x","surface":"terminal","rc":false,"status":"closed""#).conversationID == nil)
        // Started from the app and ended: a Mac that resumes ended its launch too, even if this
        // device wasn't told.
        let launched = try session(#""id":"claude:7a","agent":"claude","surface":"launched","rc":false,"status":"active""#)
        #expect(!launched.endable(in: host) && launched.resumable(in: host))
        // On an older Mac its agent may still run: End, not Resume.
        host.resumeAgents = []
        #expect(launched.endable(in: host) && !launched.resumable(in: host))
    }

    @Test func aResumptionSendsTheConversationInItsDirectory() throws {
        let s = try session(#""id":"codex:019b","agent":"codex","surface":"terminal","rc":false,"status":"closed""#)
        let request = try #require(s.resumeRequest(settings: LaunchSettings(model: "gpt-5.2-codex")))
        #expect(request.resume == "019b" && request.candidate.path == "/w/app" && !request.worktree)
        let sent = try JSONSerialization.jsonObject(with: JSONEncoder().encode(Command(HostConnection.command(request))))
            as? [String: Any]
        #expect(sent?["op"] as? String == "launch.start" && sent?["resume"] as? String == "019b")
        #expect(sent?["model"] as? String == "gpt-5.2-codex")
        // Kept across restarts as it was sent; another conversation is another request.
        let kept = try JSONDecoder().decode(LaunchRequest.self, from: JSONEncoder().encode(request))
        #expect(kept.same(as: request) && kept.resume == "019b")
        var other = request
        other.resume = "019c"
        #expect(!other.same(as: request))
        // A conversation goes on in its own directory, never a worktree.
        let git = LaunchRequest(agent: .claude, candidate: LaunchCandidate(name: "a", path: "/a", lastUsed: 0, git: true),
                                worktree: true, prompt: "", resume: "6f1e")
        #expect(!git.worktree)
    }

    @Test func itStartsFromItsOwnSettingsNotTheLastLaunchs() throws {
        let before = LaunchSettings.remembered(for: .claude)
        defer { LaunchSettings.remember(before, for: .claude) }
        LaunchSettings.remember(LaunchSettings(model: "opus", mode: "acceptEdits"), for: .claude)
        let host = FakeHosts().connection
        // All left to the agent: Default, not what another session was launched with.
        let standard = try session(#""id":"claude:7a","agent":"claude","surface":"launched","rc":false,"status":"active","launch":{"id":"k","held":"released"}"#)
        #expect(standard.resumeSettings(in: host).settings == LaunchSettings())
        let own = try session(#""id":"claude:7b","agent":"claude","surface":"launched","rc":false,"status":"active","launch":{"id":"l","held":"released","settings":{"mode":"plan"}}"#)
        #expect(own.resumeSettings(in: host).settings == LaunchSettings(mode: "plan"))
        // One attached at the Mac: not known, so Default.
        let attached = try session(#""id":"claude:7c","agent":"claude","surface":"terminal","rc":false,"status":"closed""#)
        #expect(attached.resumeSettings(in: host).settings == LaunchSettings())
    }

    @Test func aNameTheUserClearedDoesNotComeBackFromTheHistory() async throws {
        let host = FakeHosts().connection
        func list(_ title: String) async throws {
            host.demoAnswer = { _ in
                try? JSONDecoder().decode(CommandResult.self, from: Data(#"{"t":"result","ok":true,"data":{"conversations":[{"id":"6f1e","title":"\#(title)"}]}}"#.utf8))
            }
            _ = try await host.history(agent: .claude, path: "/w/app", cursor: nil)
        }
        func update(_ seq: Int, _ more: String) -> Data {
            Data(#"{"t":"event","s":"claude:6f1e","seq":\#(seq),"at":1,"kind":"session.updated","id":"claude:6f1e","agent":"claude","cwd":"/w/app","surface":"launched","rc":true,"status":"active","turn":"idle"\#(more)}"#.utf8)
        }
        let welcome = Data(#"{"t":"welcome","clock":1,"host":{"name":"mac","version":"1"},"sessions":[]}"#.utf8)
        host.demo([welcome, Data(#"{"t":"caught_up"}"#.utf8)], path: .local)
        // Listed by its name before it was a session here, and while it is one.
        try await list("My name")
        host.demo([update(1, #","label":"My name""#)])
        let s = try #require(host.sessions["claude:6f1e"])
        #expect(s.title == "My name" && s.conversationTitle == nil)
        try await list("My name")
        host.demo([update(2, "")])
        #expect(s.title == "app")
        // Without a name of the user's, the Mac's title is the conversation's.
        try await list("Login redirect loop")
        #expect(s.title == "Login redirect loop")
    }

    @Test func aResumeGoesOnlyToAMacThatTakesIt() async throws {
        let hosts = FakeHosts()
        let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1"}}"#.utf8)
        // This Mac resumes Claude Code's conversations, not Codex's.
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true,
            answer: { message in
                switch message["op"] {
                case .string("launch.models"):
                    return ["data": .object(["models": .array([]), "resume": .bool(message["agent"] == .string("claude"))])]
                case .string("launch.start"):
                    return ["data": .object(["launch": .string("k1")])]
                default:
                    return nil
                }
            })
        let endpoint = daemon.endpoint
        hosts.connection.connect = { host, keys, hello, _ throws(ConnectionError) in
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, at: endpoint)
        }
        let host = hosts.connection
        // What an earlier connection said doesn't count.
        host.resumeAgents = [.claude, .codex]
        host.start()
        defer { host.stop() }
        #expect(await eventually { host.state == .online })
        let dir = LaunchCandidate(name: "app", path: "/w/app", lastUsed: 0, git: false)
        let codex = LaunchRequest(agent: .codex, candidate: dir, worktree: false, prompt: "", resume: "019b")
        do {
            _ = try await host.launch(codex)
            Issue.record("sent to a Mac that would start a new conversation")
        } catch let failed as HostConnection.CommandFailed {
            #expect(failed.code == "unsupported")
            #expect(LaunchRefusal.text(failed, for: .resume)
                == String(localized: "Update denrei for Mac to resume conversations from this device."))
        }
        #expect(daemon.commands(on: 0, op: "launch.start").isEmpty)
        #expect(!host.resumeAgents.contains(.codex))
        let claude = LaunchRequest(agent: .claude, candidate: dir, worktree: false, prompt: "", resume: "6f1e")
        #expect(try await host.launch(claude) == "k1")
        #expect(daemon.commands(on: 0, op: "launch.start").first?["resume"] == .string("6f1e"))
        // A new conversation needs no asking.
        let models = daemon.commands(on: 0, op: "launch.models").count
        _ = try await host.launch(LaunchRequest(agent: .codex, candidate: dir, worktree: false, prompt: "go"))
        #expect(daemon.commands(on: 0, op: "launch.models").count == models)
    }

    @Test func aRefusedResumeIsTriedAgainAsANewCommand() {
        let dir = LaunchCandidate(name: "app", path: "/w/app", lastUsed: 0, git: false)
        let request = LaunchRequest(agent: .claude, candidate: dir, worktree: false, prompt: "", resume: "6f1e")
        var attempts = ResumeAttempts()
        let first = attempts.commandID(for: request)
        // No answer: sent again as the same command.
        attempts.failed(ConnectionError.notConnected)
        #expect(attempts.commandID(for: request) == first)
        // Refused (open on the Mac, say): the Mac would give that answer again for that id.
        attempts.failed(HostConnection.CommandFailed(code: "busy", message: nil))
        let second = attempts.commandID(for: request)
        #expect(second != first)
        // Another request is another command.
        var other = request
        other.prompt = "go on"
        #expect(attempts.commandID(for: other) != second)
    }

    @Test func resumeFollowsWhatHasTheConversationAtTheMac() async {
        func page(_ mac: AtMac?, cursor: String? = nil) -> PastConversations {
            let busy = mac != nil
            return PastConversations(conversations: [
                PastConversation(id: "other", running: false),
                PastConversation(id: "6f1e", running: busy, atMac: busy, mac: mac),
            ], cursor: cursor)
        }
        // The Claude app answers in it; asked again, it still does, then the Mac can't say, then
        // it is done.
        var answers: [PastConversations?] = [
            page(AtMac(place: .claudeApp, state: .busy)), page(AtMac(place: .claudeApp, state: .waiting)), nil, page(nil),
        ]
        var seen: [AtMac.State?] = []
        let hold = ResumeHold()
        await hold.follow("6f1e", every: .milliseconds(1), while: {
            seen.append(hold.mac?.state)
            return hold.atMac
        }) { _ in
            guard let next = answers.removeFirst() else { throw ConnectionError.notConnected }
            return next
        }
        #expect(seen == [.busy, .waiting, .waiting, nil])
        #expect(hold.known && !hold.atMac && answers.isEmpty)

        // An older one is on a later page; one that isn't there says nothing.
        var asked: [String?] = []
        let older = ResumeHold()
        await older.look(for: "6f1e") { cursor in
            asked.append(cursor)
            return cursor == "2" ? page(AtMac(place: .terminal, state: .idle, hold: "h"))
                : PastConversations(conversations: [], cursor: cursor == nil ? "1" : "2")
        }
        #expect(asked == [nil, "1", "2"] && older.mac?.hold == "h")
        let none = ResumeHold()
        await none.look(for: "6f1e") { _ in PastConversations(conversations: [], cursor: nil) }
        #expect(!none.known)
    }

    @Test func theMacSaysWhetherItResumes() {
        #expect(HostConnection.resumes(data: .object(["models": .array([]), "resume": .bool(true)])))
        #expect(!HostConnection.resumes(data: .object(["models": .array([])])))
    }

    @Test func aSessionIsNamedByTheUserThenTheAgent() throws {
        let titled = try session(#""id":"claude:6f1e","agent":"claude","surface":"terminal","rc":true,"status":"active","title":"Fix the login""#)
        #expect(titled.title == "Fix the login")
        let renamed = try session(#""id":"claude:6f1e","agent":"claude","surface":"terminal","rc":true,"status":"active","title":"Fix the login","label":"Login""#)
        #expect(renamed.title == "Login")
        #expect(try session(#""id":"claude:6f1e","agent":"claude","surface":"terminal","rc":true,"status":"active""#).title == "app")
    }

    @Test func aSessionNamedAfterItsDirectoryIsNamedByWhatWasSaid() async throws {
        func named(_ title: String, cwd: String = "/w/app") throws -> SessionModel {
            let s = try session(#""id":"claude:6f1e","agent":"claude","surface":"launched","rc":true,"status":"active","title":"\#(title)""#)
            s.summary.cwd = cwd
            return s
        }
        func said(_ seq: Int, _ text: String, _ more: String = "") throws -> Event {
            let json = #"{"t":"event","s":"claude:6f1e","seq":\#(seq),"at":1,"kind":"message.user","origin":"device","text":"\#(text)"\#(more)}"#
            guard case .event(let e) = try ServerMessage(json: Data(json.utf8)) else { throw DenreiError.malformed("event") }
            return e
        }
        let s = try named("app")
        #expect(s.title == "app")
        // The latest instruction, its first line.
        try s.apply(said(1, "Fix the login"), live: false)
        try s.apply(said(2, "\\n  Now the tests\\nall of them"), live: true)
        #expect(s.title == "Now the tests")
        // One with only images doesn't name it; a command does, as typed.
        try s.apply(said(3, ""), live: true)
        #expect(s.title == "Now the tests")
        try s.apply(said(4, "Review it", #","command":{"name":"review-pr","args":"42"}"#), live: true)
        #expect(s.title == "/review-pr 42")
        try s.apply(said(5, String(repeating: "a", count: 100)), live: true)
        #expect(s.title == String(repeating: "a", count: 80) + "…")
        // Its conversation's title comes first, and the agent's own or the user's before all.
        s.conversationTitle = "Login redirect loop"
        #expect(s.title == "Login redirect loop")
        s.summary.title = "Fix the redirect"
        #expect(s.title == "Fix the redirect")
        s.summary.label = "app"
        #expect(s.title == "app")
        // The title the Mac listed may have been a name the user gave: cleared, it doesn't
        // come back.
        s.summary.title = nil
        #expect(s.conversationTitle == nil)
        s.summary.label = nil
        #expect(s.title == String(repeating: "a", count: 80) + "…")
        // A worktree's session named after the repository.
        let worktree = try named("app", cwd: "/w/app/.claude/worktrees/k3v9")
        #expect(worktree.title == "k3v9")
        try worktree.apply(said(1, "Fix the login"), live: true)
        #expect(worktree.title == "Fix the login")
    }

    @Test func pastConversationsAreRead() {
        let page = PastConversations(data: .object([
            "conversations": .array([
                .object(["id": .string("a"), "title": .string("  Fix the login  "), "updated_at": .integer(1_700_000_000_000),
                         "running": .bool(true)]),
                .object(["id": .string("b"), "title": .string("")]),
                .object(["title": .string("no id")]),
            ]),
            "cursor": .string("next"),
        ]))
        #expect(page.conversations.map(\.id) == ["a", "b"])
        #expect(page.conversations[0].title == "Fix the login" && page.conversations[0].running)
        #expect(page.conversations[0].updated == Date(timeIntervalSince1970: 1_700_000_000))
        #expect(page.conversations[1].title == nil && !page.conversations[1].running)
        #expect(page.cursor == "next")
        #expect(PastConversations(data: nil).conversations.isEmpty)
    }

    @Test func refusalsReadClearly() {
        func text(_ code: String) -> String {
            LaunchRefusal.text(HostConnection.CommandFailed(code: code, message: nil), for: .resume)
        }
        #expect(text("busy") == String(localized: "This conversation is open on the Mac. Close it there to resume it here."))
        #expect(text("unsupported") == String(localized: "Update denrei for Mac to resume conversations from this device."))
        #expect(text("not_found") == String(localized: "The Mac no longer has this conversation."))
        // The Mac's words, when it gives them: they say which case it is.
        let running = HostConnection.CommandFailed(
            code: "busy", message: MacText("the conversation is open elsewhere; close it there first",
                                           detail: .object(["code": .string("resume_running")])))
        #expect(LaunchRefusal.text(running, for: .resume) == running.userText)
        // The others read as a launch's.
        #expect(text("limit") == LaunchRefusal.text(HostConnection.CommandFailed(code: "limit", message: nil), for: .start))
    }

    @Test func onlyTheLatestHistoryRequestCounts() {
        var requests = HistoryRequests()
        let older = requests.begin()
        let latest = requests.begin()
        #expect(!requests.isLatest(older))
        #expect(requests.isLatest(latest))
        // An older Mac's `unsupported`, answered after a newer request was sent, hides
        // nothing.
        requests.refused(older)
        #expect(!requests.unsupported)
        requests.refused(latest)
        #expect(requests.unsupported)
    }

    private func page(_ ids: [String], cursor: String? = nil) -> PastConversations {
        PastConversations(conversations: ids.map { PastConversation(id: $0, running: false) }, cursor: cursor)
    }

    @Test func theConversationPickedStaysUntilAnotherDirectoryIsPicked() async {
        let choice = ConversationChoice()
        choice.move(to: "/w/app", of: .claude)
        await choice.load { cursor in
            #expect(cursor == nil)
            return page(["a", "b"], cursor: "2")
        }
        #expect(choice.list.conversations.map(\.id) == ["a", "b"] && !choice.loading && choice.error == nil)
        // The next page, which repeats one the Mac's list moved meanwhile.
        await choice.load(more: true) { cursor in
            #expect(cursor == "2")
            return page(["b", "c"])
        }
        #expect(choice.list.conversations.map(\.id) == ["a", "b", "c"] && choice.list.cursor == nil)
        // No page after the last.
        await choice.load(more: true) { _ in
            Issue.record("asked for a page there isn't")
            return page([])
        }
        choice.pick(choice.list.conversations[1])
        // The connection lost and back: listed anew, still picked.
        choice.notConnected()
        #expect(choice.list.conversations.isEmpty && choice.error != nil && choice.picked?.id == "b")
        await choice.load { _ in page(["a"]) }
        #expect(choice.error == nil && choice.picked?.id == "b")
        choice.move(to: "/w/other", of: .claude)
        #expect(choice.list.conversations.isEmpty && choice.picked == nil)
    }

    @Test func aPageThatFailsIsAskedForAgainAndALateOneIsDropped() async {
        let choice = ConversationChoice()
        await choice.load { _ in page(["a"], cursor: "1") }
        await choice.load(more: true) { _ in throw ConnectionError.notConnected }
        // What was listed stays, with the page to ask for again.
        #expect(choice.error != nil && !choice.loading)
        #expect(choice.list.conversations.map(\.id) == ["a"] && choice.list.cursor == "1")
        // Another directory is picked while its answer is under way.
        await choice.load(more: true) { _ in
            choice.move(to: "/w/other", of: .claude)
            return page(["late"])
        }
        #expect(choice.list.conversations.isEmpty && !choice.loading && choice.error == nil)
        // An older Mac: not asked again.
        await choice.load { _ in throw HostConnection.CommandFailed(code: "unsupported", message: nil) }
        #expect(choice.unsupported && choice.error == nil)
        await choice.load { _ in
            Issue.record("asked a Mac that doesn't know")
            return page([])
        }
    }

    @Test func aPageWithNothingToShowIsFollowedByTheNext() async {
        let choice = ConversationChoice()
        var asked: [String?] = []
        await choice.load { cursor in
            asked.append(cursor)
            return switch cursor {
            case nil: page([], cursor: "1")
            case "1": page([], cursor: "2")
            default: page(["a"], cursor: "3")
            }
        }
        #expect(asked == [nil, "1", "2"] && choice.list.conversations.map(\.id) == ["a"] && choice.list.cursor == "3")
        // While searching, up to one that matches; the others are listed all the same.
        asked = []
        await choice.load(more: true, shows: { $0.id == "d" }) { cursor in
            asked.append(cursor)
            return switch cursor {
            case "3": page(["b"], cursor: "4")
            case "4": page([], cursor: "5")
            case "5": page(["c", "d"], cursor: "6")
            default: page([])
            }
        }
        #expect(asked == ["3", "4", "5"] && choice.list.conversations.map(\.id) == ["a", "b", "c", "d"])
        // Not without end: the user asks for more.
        asked = []
        await choice.load(more: true, shows: { _ in false }) { cursor in
            asked.append(cursor)
            return page([], cursor: (cursor ?? "") + "+")
        }
        #expect(asked.count == ConversationChoice.pages && choice.list.cursor != nil && !choice.loading && choice.error == nil)
    }

    @Test func aCursorTheMacNoLongerTakesStartsTheListAgain() async {
        let choice = ConversationChoice()
        await choice.load { _ in page(["a", "gone"], cursor: "50") }
        choice.pick(choice.list.conversations[0])
        var asked: [String?] = []
        await choice.load(more: true) { cursor in
            asked.append(cursor)
            guard cursor == nil else { throw HostConnection.CommandFailed(code: "bad_request", message: nil) }
            return page(["new", "a"], cursor: "7")
        }
        #expect(asked == ["50", nil] && choice.error == nil && !choice.loading)
        #expect(choice.list.conversations.map(\.id) == ["new", "a"] && choice.list.cursor == "7" && choice.picked?.id == "a")
        // Refused for something else: said.
        await choice.load { _ in throw HostConnection.CommandFailed(code: "bad_request", message: nil) }
        #expect(choice.error != nil)
    }

    @Test func aRequestPutBackPicksItsConversationAgain() async throws {
        let dir = LaunchCandidate(name: "app", path: "/w/app", lastUsed: 0, git: true)
        let request = LaunchRequest(agent: .claude, candidate: dir, worktree: false, prompt: "go on", resume: "b", resumeTitle: "Fix it")
        // As stored, across a restart of the app.
        let stored = try JSONDecoder().decode(LaunchRequest.self, from: JSONEncoder().encode(request))
        let kept = try #require(stored.kept)
        #expect(kept.candidate.path == "/w/app" && kept.conversation.id == "b" && kept.conversation.title == "Fix it")
        #expect(LaunchRequest(agent: .claude, candidate: dir, worktree: false, prompt: "").kept == nil)

        let choice = ConversationChoice()
        choice.keep(kept)
        // The directories are listed: none is picked yet.
        choice.move(to: nil, of: .claude)
        #expect(choice.picked == nil && choice.kept == kept)
        choice.move(to: "/w/app", of: .claude)
        #expect(choice.picked?.id == "b")
        // Its directory listed anew (a search of them, say), and picked again.
        choice.move(to: nil, of: .claude)
        choice.move(to: "/w/app", of: .claude)
        #expect(choice.picked?.id == "b")
        // Only New Conversation gives it up, or another directory or agent.
        choice.pick(nil)
        choice.move(to: "/w/app", of: .claude)
        #expect(choice.picked == nil && choice.kept == nil)
        choice.keep(kept)
        choice.move(to: "/w/other", of: .claude)
        choice.move(to: "/w/app", of: .claude)
        #expect(choice.picked == nil)
        choice.keep(kept)
        choice.move(to: nil, of: .codex)
        #expect(choice.kept == nil)

        // Kept without its title (by an earlier version of the app): the list has it.
        choice.keep(LaunchRequest(agent: .claude, candidate: dir, worktree: false, prompt: "", resume: "b").kept)
        choice.move(to: "/w/app", of: .claude)
        await choice.load { _ in
            PastConversations(conversations: [PastConversation(id: "b", title: "Listed", running: false)], cursor: nil)
        }
        #expect(choice.picked?.title == "Listed")
    }

    @Test func theLockKeepsTheConversationPicked() throws {
        let dir = LaunchCandidate(name: "app", path: "/w/app", lastUsed: 0, git: false)
        let kept = LaunchRequest(agent: .claude, candidate: dir, worktree: false, prompt: "", resume: "b").kept
        let form = LaunchForm(editing: true, conversation: kept)
        #expect(form.kept(locked: true, taken: false)?.given(over: LaunchForm()).conversation == kept)
    }

    @Test func pastConversationsAreGroupedByDayAndSearchedByTitle() throws {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = try #require(TimeZone(identifier: "Asia/Tokyo"))
        let now = try #require(calendar.date(from: DateComponents(year: 2026, month: 12, day: 23, hour: 1)))
        func past(_ id: String, _ hours: Double?, _ title: String?) -> PastConversation {
            PastConversation(id: id, title: title, updated: hours.map { now.addingTimeInterval(-$0 * 3600) }, running: false)
        }
        let all = [
            past("ahead", -0.1, "Clock"), past("today", 0.5, "Fix the login"), past("yesterday", 2, "Café menu"),
            past("earlier", 26, "ログインを直す"), past("unknown", nil, nil),
        ]
        func ids(_ query: String = "") -> [[String]] {
            ConversationDay.days(all, matching: query, now: now, calendar: calendar).map { $0.conversations.map(\.id) }
        }
        let days = ConversationDay.days(all, now: now, calendar: calendar)
        #expect(days.map(\.id) == [.today, .yesterday, .earlier])
        #expect(ids() == [["ahead", "today"], ["yesterday"], ["earlier", "unknown"]])
        #expect(ids(" LOGIN ") == [["today"]])
        #expect(ids("cafe") == [["yesterday"]])
        #expect(ids("ログイン") == [["earlier"]])
        #expect(ids("nothing like it").isEmpty)
    }
}
