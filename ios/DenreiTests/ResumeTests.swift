@testable import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// Resuming a conversation: when it is offered, what is sent, and how refusals read.
@MainActor
struct ResumeTests {
    private func session(_ fields: String) throws -> SessionModel {
        try .told(#"{"cwd":"/w/app","turn":"idle","last_seq":1,"# + fields + "}")
    }

    @Test func offeredForEndedSessionsTheMacResumes() throws {
        func resumed(_ fields: String, by agents: Set<Agent> = [.claude]) throws -> SessionModel {
            let s = try session(fields)
            s.host.resumeAgents = agents
            return s
        }
        let closed = try session(#""id":"claude:6f1e","agent":"claude","surface":"terminal","rc":false,"status":"closed""#)
        #expect(closed.may.conversation == "6f1e")
        // Not until the Mac says it resumes the agent's conversations.
        #expect(!closed.may.resume)
        closed.host.resumeAgents = [.claude]
        #expect(closed.may.resume)
        // Not used from here any more, and maybe still open at the Mac: the sheet says so.
        let disconnected = try resumed(#""id":"claude:6f1e","agent":"claude","surface":"terminal","rc":false,"status":"active""#)
        #expect(disconnected.may.resume && disconnected.may.maybeOpenAtMac && !closed.may.maybeOpenAtMac)
        // Not ended: not.
        #expect(try !resumed(#""id":"claude:6f1e","agent":"claude","surface":"terminal","rc":true,"status":"active""#).may.resume)
        // Another agent's, or one the Mac doesn't resume: not.
        #expect(try !resumed(#""id":"codex:019b","agent":"codex","surface":"terminal","rc":false,"status":"closed""#).may.resume)
        #expect(try session(#""id":"x:1","agent":"x","surface":"terminal","rc":false,"status":"closed""#).may.conversation == nil)
        // Started from the app and ended: a Mac that resumes ended its launch too, even if this
        // device wasn't told.
        let launched = try resumed(#""id":"claude:7a","agent":"claude","surface":"launched","rc":false,"status":"active""#)
        #expect(!launched.may.end && launched.may.resume)
        // On an older Mac its agent may still run: End, not Resume.
        launched.host.resumeAgents = []
        #expect(launched.may.end && !launched.may.resume)
    }

    @Test func aResumptionSendsTheConversationInItsDirectory() throws {
        let s = try session(#""id":"codex:019b","agent":"codex","surface":"terminal","rc":false,"status":"closed""#)
        let request = try #require(s.resumeRequest(settings: LaunchSettings(model: "gpt-5.2-codex")))
        #expect(request.resume == "019b" && request.candidate.path == "/w/app" && !request.worktree)
        let sent = try JSONSerialization.jsonObject(with: JSONEncoder().encode(Command(HostConnection.command(request))))
            as? [String: Any]
        #expect(sent?["op"] as? String == "launch.start" && sent?["resume"] as? String == "019b")
        #expect(sent?["model"] as? String == "gpt-5.2-codex")
        // The core gives it back as it was sent.
        let kept = try JSONDecoder().decode(LaunchRequest.self, from: JSONEncoder().encode(request.inJSON))
        #expect(kept == request)
    }

    @Test func itStartsFromItsOwnSettingsNotTheLastLaunchs() throws {
        let before = LaunchSettings.remembered(for: .claude)
        defer { LaunchSettings.remember(before, for: .claude) }
        LaunchSettings.remember(LaunchSettings(model: "opus", mode: "acceptEdits"), for: .claude)
        // All left to the agent: Default, not what another session was launched with.
        let standard = try session(#""id":"claude:7a","agent":"claude","surface":"launched","rc":false,"status":"active","launch":{"id":"k","held":"released"}"#)
        #expect(standard.host.resuming(standard).draft.shown.settings == LaunchSettings())
        let own = try session(#""id":"claude:7b","agent":"claude","surface":"launched","rc":false,"status":"active","launch":{"id":"l","held":"released","settings":{"mode":"plan"}}"#)
        #expect(own.host.resuming(own).draft.shown.settings == LaunchSettings(mode: "plan"))
        // One attached at the Mac: not known, so Default.
        let attached = try session(#""id":"claude:7c","agent":"claude","surface":"terminal","rc":false,"status":"closed""#)
        #expect(attached.host.resuming(attached).draft.shown.settings == LaunchSettings())
    }

    @Test func aNameTheUserClearedDoesNotComeBackFromTheHistory() throws {
        let host = FakeHosts().connection
        func list(_ title: String) {
            let _: String? = host.did(resume: 0, CoreCall("listed", [
                "agent": Agent.claude.rawValue, "page": 1,
                "data": resultData(.object(["conversations": .array([.object(["id": .string("6f1e"), "title": .string(title)])])])),
            ]))
        }
        func update(_ seq: Int, _ more: String) -> Data {
            Data(#"{"t":"event","s":"claude:6f1e","seq":\#(seq),"at":1,"kind":"session.updated","id":"claude:6f1e","agent":"claude","cwd":"/w/app","surface":"launched","rc":true,"status":"active","turn":"idle"\#(more)}"#.utf8)
        }
        let welcome = Data(#"{"t":"welcome","clock":1,"host":{"name":"mac","version":"1"},"sessions":[]}"#.utf8)
        host.demo([welcome, Data(#"{"t":"caught_up"}"#.utf8)], path: .local)
        // Listed by its name before it was a session here, and while it is one.
        list("My name")
        host.demo([update(1, #","label":"My name""#)])
        let s = try #require(host.sessions["claude:6f1e"])
        #expect(s.title == "My name")
        list("My name")
        host.demo([update(2, "")])
        #expect(s.title == "app")
        // Without a name of the user's, the Mac's title is the conversation's.
        list("Login redirect loop")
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
                == String(localized: "Update Denrei for Mac to resume conversations from this device."))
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

    @Test func resumeFollowsWhatHasTheConversationAtTheMac() async throws {
        let s = try session(#""id":"claude:6f1e","agent":"claude","surface":"terminal","rc":false,"status":"closed""#)
        s.host.demo([], path: .local)
        s.host.resumeAgents = [.claude]
        let form = s.host.resuming(s)
        // The Claude app answers in it; asked again, it still does, then the Mac can't say, then
        // it is done.
        func page(_ more: String) -> String { #"{"conversations":[{"id":"other"},{"id":"6f1e"\#(more)}]}"# }
        var answers = [
            page(#","running":true,"at_mac":true,"mac":{"place":"claude_app","state":"busy"}"#),
            page(#","running":true,"at_mac":true,"mac":{"place":"claude_app","state":"waiting"}"#), nil, page(""),
        ]
        var seen: [String?] = []
        s.host.demoAnswer = { _ in
            seen.append(form.says)
            guard let data = answers.removeFirst() else { return nil }
            return try? JSONDecoder().decode(CommandResult.self, from: Data(#"{"t":"result","ok":true,"data":\#(data)}"#.utf8))
        }
        await form.followAtMac(every: .milliseconds(1))
        let working = String(localized: "The Claude app at the Mac works in this conversation. Resume it here once that is done.")
        #expect(seen == [nil, working, working, working])
        #expect(form.says == nil && answers.isEmpty)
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

    @Test func aSessionNamedAfterItsDirectoryIsNamedByWhatWasSaid() throws {
        func update(_ more: String, cwd: String = "/w/app") -> String {
            #"{"id":"claude:6f1e","agent":"claude","surface":"launched","rc":true,"status":"active","turn":"idle","last_seq":0,"cwd":"\#(cwd)"\#(more)}"#
        }
        func said(_ seq: Int, _ text: String, _ more: String = "") -> String {
            #"{"t":"event","s":"claude:6f1e","seq":\#(seq),"at":1,"kind":"message.user","origin":"device","text":"\#(text)"\#(more)}"#
        }
        let s = try SessionModel.told(update(#","title":"app""#))
        #expect(s.title == "app")
        // The latest instruction, its first line.
        s.apply(said(1, "Fix the login"), live: false)
        s.apply(said(2, "\\n  Now the tests\\nall of them"), live: true)
        #expect(s.title == "Now the tests")
        // One with only images doesn't name it; a command does, as typed.
        s.apply(said(3, ""), live: true)
        #expect(s.title == "Now the tests")
        s.apply(said(4, "Review it", #","command":{"name":"review-pr","args":"42"}"#), live: true)
        #expect(s.title == "/review-pr 42")
        s.apply(said(5, String(repeating: "a", count: 100)), live: true)
        #expect(s.title == String(repeating: "a", count: 80) + "…")
        // Its conversation's title comes first, and the agent's own or the user's before all.
        let _: String? = s.host.did(resume: 0, CoreCall("listed", [
            "agent": Agent.claude.rawValue, "page": 1,
            "data": resultData(.object(["conversations": .array([.object(["id": .string("6f1e"), "title": .string("Login redirect loop")])])])),
        ]))
        #expect(s.title == "Login redirect loop")
        s.welcomed(update(#","title":"Fix the redirect""#))
        #expect(s.title == "Fix the redirect")
        s.welcomed(update(#","title":"Fix the redirect","label":"app""#))
        #expect(s.title == "app")
        // The title the Mac listed may have been a name the user gave: cleared, it doesn't
        // come back.
        s.welcomed(update(""))
        #expect(s.title == String(repeating: "a", count: 80) + "…")
        // A worktree's session named after the repository.
        let worktree = try SessionModel.told(update(#","title":"app""#, cwd: "/w/app/.claude/worktrees/k3v9"))
        #expect(worktree.title == "app")
        worktree.apply(said(1, "Fix the login"), live: true)
        #expect(worktree.title == "Fix the login")
    }

    @Test func refusalsReadClearly() {
        func text(_ code: String) -> String {
            LaunchRefusal.text(HostConnection.CommandFailed(code: code, message: nil), for: .resume)
        }
        #expect(text("busy") == String(localized: "This conversation is open on the Mac. Close it there to resume it here."))
        #expect(text("unsupported") == String(localized: "Update Denrei for Mac to resume conversations from this device."))
        #expect(text("not_found") == String(localized: "The Mac no longer has this conversation."))
        // The Mac's words, when it gives them: they say which case it is.
        let running = HostConnection.CommandFailed(
            code: "busy", message: MacText("the conversation is open elsewhere; close it there first",
                                           detail: .object(["code": .string("resume_running")])))
        #expect(LaunchRefusal.text(running, for: .resume) == running.userText)
        // The others read as a launch's.
        #expect(text("limit") == LaunchRefusal.text(HostConnection.CommandFailed(code: "limit", message: nil), for: .start))
    }

    @Test func pastConversationsAreGroupedByDayAndSearchedByTitle() throws {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = try #require(TimeZone(identifier: "Asia/Tokyo"))
        let now = try #require(calendar.date(from: DateComponents(year: 2026, month: 12, day: 23, hour: 1)))
        func past(_ id: String, _ hours: Double?, _ title: String?) throws -> PastConversation {
            let updated = hours.map { now.addingTimeInterval(-$0 * 3600).unixMilliseconds }
            return try JSONDecoder().decode(
                PastConversation.self, from: JSONEncoder().encode(CoreFields(["id": id, "title": title, "updated": updated]).inJSON))
        }
        let all = try [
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
