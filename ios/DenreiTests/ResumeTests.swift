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

    @Test func offeredForClosedAndDisconnectedSessionsTheMacResumes() throws {
        let host = FakeHosts().connection
        let closed = try session(#""id":"claude:6f1e","agent":"claude","surface":"terminal","rc":false,"status":"closed""#)
        #expect(closed.conversationID == "6f1e")
        // Not until the Mac says it resumes the agent's conversations.
        #expect(!closed.resumable(in: host))
        host.resumeAgents = [.claude]
        #expect(closed.resumable(in: host))
        let disconnected = try session(#""id":"claude:6f1e","agent":"claude","surface":"terminal","rc":false,"status":"active""#)
        #expect(disconnected.resumable(in: host))
        // Connected: not.
        #expect(try !session(#""id":"claude:6f1e","agent":"claude","surface":"terminal","rc":true,"status":"active""#)
            .resumable(in: host))
        // Another agent's, or one the Mac doesn't resume: not.
        #expect(try !session(#""id":"codex:019b","agent":"codex","surface":"terminal","rc":false,"status":"closed""#)
            .resumable(in: host))
        #expect(try session(#""id":"x:1","agent":"x","surface":"terminal","rc":false,"status":"closed""#).conversationID == nil)
        // Launched, its launch maybe still running: End, not Resume.
        let launched = try session(#""id":"claude:7a","agent":"claude","surface":"launched","rc":false,"status":"active""#)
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

    @Test func pastConversationsAreRead() {
        let page = PastConversations(data: .object([
            "conversations": .array([
                .object(["id": .string("a"), "title": .string("  Fix the login  "), "updated_at": .integer(1_700_000_000_000),
                         "running": .bool(true), "session": .string("claude:a")]),
                .object(["id": .string("b"), "title": .string("")]),
                .object(["title": .string("no id")]),
            ]),
            "cursor": .string("next"),
        ]))
        #expect(page.conversations.map(\.id) == ["a", "b"])
        #expect(page.conversations[0].title == "Fix the login" && page.conversations[0].running && page.conversations[0].denrei)
        #expect(page.conversations[0].updated == Date(timeIntervalSince1970: 1_700_000_000))
        #expect(page.conversations[1].title == nil && !page.conversations[1].running && !page.conversations[1].denrei)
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
}
