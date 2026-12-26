@testable import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// Where a launched Claude Code conversation is, Open on Mac's command, and how refusals read.
@MainActor
struct AtMacTests {
    private func session(_ fields: String, launch: String? = nil) throws -> SessionModel {
        let reference = launch.map { #","launch":{"id":"k1","#  + $0 + "}" } ?? ""
        let json = #"{"t":"welcome","host":{"name":"mac"},"clock":1,"sessions":[{"cwd":"/w/app","last_seq":1,"synced":true,"#
            + fields + reference + "}]}"
        guard case .welcome(let w) = try ServerMessage(json: Data(json.utf8)), let s = w.sessions.first else {
            throw DenreiError.malformed("welcome")
        }
        return SessionModel(summary: s)
    }

    private let claude = #""id":"claude:b3372839-fda9-47d8-b7f2-3e6aa5b5761c","agent":"claude","surface":"launched","status":"active""#

    @Test func whereTheConversationIsReadsFromTheLaunch() throws {
        let running = try session(claude + #","rc":true,"turn":"idle""#, launch: #""held":"daemon""#)
        #expect(running.held == .daemon && !running.openAtMac)
        // Open in a terminal at the Mac: what is sent waits for it to be closed there.
        let atMac = try session(claude + #","rc":true,"turn":"idle""#, launch: #""held":"mac""#)
        #expect(atMac.held == .mac && atMac.openAtMac)
        #expect(try session(claude + #","rc":true,"turn":"idle""#, launch: #""held":"leftover""#).held == .leftover)
        // A Mac that doesn't say where the conversation is, and a value this app doesn't know.
        #expect(try session(claude + #","rc":true,"turn":"idle""#, launch: #""attach_hint":"claude attach b3""#).held == nil)
        #expect(try session(claude + #","rc":true,"turn":"idle""#, launch: #""held":"elsewhere""#).held == nil)
        // Once closed, it isn't open at the Mac for this app any more.
        let closed = try session(#""id":"claude:b3","agent":"claude","surface":"launched","status":"closed","rc":false,"turn":"idle""#,
                                 launch: #""held":"mac""#)
        #expect(!closed.openAtMac)
    }

    @Test func openOnMacShowsTheCommandThatHandsTheConversationOver() async throws {
        let hosts = FakeHosts()
        func launched(_ id: String, _ launch: String, status: String = "active", rc: Bool = true) -> String {
            #"{"id":"\#(id)","agent":"claude","cwd":"/w/app","surface":"launched","rc":\#(rc),"status":"\#(status)","turn":"idle","launch":{\#(launch)}}"#
        }
        let sessions = [
            // The Mac's denrei has it, or had it: `denrei resume` hands it over when it runs.
            // Open at the Mac, or held by a process from before a restart, nothing opens it.
            launched("claude:d-1", #""id":"k1","held":"daemon""#),
            launched("claude:m-1", #""id":"k2","held":"mac""#),
            launched("claude:l-1", #""id":"k3","held":"leftover""#),
            launched("claude:r-1", #""id":"k4","held":"released","attach_hint":"claude --resume r-1""#),
            // Its launch ended: `denrei resume` doesn't list it, so Claude Code's own command,
            // only once nothing runs it.
            launched("claude:e-1", #""id":"k5","held":"released","attach_hint":"claude --resume e-1""#, rc: false),
            launched("claude:f-1", #""id":"k6","held":"mac""#, rc: false),
            launched("claude:c-1", #""id":"k7","held":"released""#, status: "closed", rc: false),
            // A Mac that doesn't say where the conversation is, and Codex: the Mac's own hint.
            launched("claude:o-1", #""id":"k8","attach_hint":"claude attach o-1""#),
            #"{"id":"codex:x-1","agent":"codex","cwd":"/w/app","surface":"launched","rc":true,"status":"active","turn":"idle","launch":{"id":"k9","attach_hint":"codex resume x-1"}}"#,
            // Started at the Mac: nothing to open.
            #"{"id":"claude:t-1","agent":"claude","cwd":"/w/app","surface":"terminal","rc":true,"status":"active","turn":"idle"}"#,
        ]
        let launches = (1...9).map { n -> String in
            let ended = n == 5 || n == 6 || n == 7
            return #"{"launch":"k\#(n)","agent":"claude","path":"/w/app","state":"\#(ended ? "ended" : "bound")","device":"phone"}"#
        }
        let welcome = Data(#"{"t":"welcome","clock":1,"host":{"name":"mac","version":"1"},"sessions":[\#(sessions.joined(separator: ","))],"launches":[\#(launches.joined(separator: ","))]}"#.utf8)
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true)
        let endpoint = daemon.endpoint
        hosts.connection.connect = { host, keys, hello, _ throws(ConnectionError) in
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, at: endpoint)
        }
        let host = hosts.connection
        host.start()
        #expect(await eventually { host.state == .online && host.sessions.count == sessions.count })
        func command(_ id: String) -> String? { host.sessions[id]?.commandAtMac(in: host) }

        #expect(command("claude:m-1") == nil && command("claude:l-1") == nil)
        for id in ["d-1", "r-1"] {
            #expect(command("claude:\(id)") == "denrei resume \(id)")
            #expect(host.sessions["claude:\(id)"]?.handsOverAtMac(in: host) == true)
        }
        #expect(command("claude:e-1") == "claude --resume e-1")
        #expect(host.sessions["claude:e-1"]?.handsOverAtMac(in: host) == false)
        #expect(command("claude:f-1") == nil && command("claude:c-1") == "claude --resume c-1")
        #expect(command("claude:o-1") == "claude attach o-1" && command("codex:x-1") == "codex resume x-1")
        #expect(command("claude:t-1") == nil)

        // The connection lost: `denrei resume` stays good, Claude Code's own command doesn't,
        // since what the app last heard may be out of date.
        host.stop()
        #expect(await eventually { host.state != .online })
        #expect(command("claude:d-1") == "denrei resume d-1")
        #expect(command("claude:e-1") == nil && command("claude:c-1") == nil)
        #expect(command("claude:o-1") == "claude attach o-1")
    }

    @Test func aCodexSessionOpensAtTheMacBesidesOnlyOnAMacThatRunsItsThread() throws {
        let host = FakeHosts().connection
        let codex = try session(#""id":"codex:019b","agent":"codex","surface":"launched","status":"active","rc":true,"turn":"idle""#,
                                launch: #""attach_hint":"codex resume 019b""#)
        // Not known yet: only what is true of any Mac.
        #expect(codex.openingAtMac(in: host) == .there)
        // An older Mac answered, and resumes no Codex conversation: it runs `codex exec`.
        host.models[.codex] = []
        #expect(codex.openingAtMac(in: host) == .onceEnded)
        host.resumeAgents = [.codex]
        #expect(codex.openingAtMac(in: host) == .besides)
        // Claude Code goes on there.
        let claude = try session(claude + #","rc":true,"turn":"idle""#, launch: #""held":"daemon""#)
        #expect(claude.openingAtMac(in: host) == .there)
    }

    @Test func refusalsReadClearly() {
        // An older Mac refuses an instruction while the conversation is open at the Mac: the
        // app's words, the Mac's adding nothing.
        let atMac = HostConnection.CommandFailed(
            code: "at_mac", message: MacText("the conversation is open at the Mac; close it there, then send again",
                                             detail: .object(["code": .string("open_at_mac")])))
        #expect(atMac.userText == String(localized: "This conversation is open at the Mac. Close it there to continue here."))
        // While the Mac lets go after the turn: its words, as they are.
        let releasing = MacText("Denrei lets go of this conversation when its turn ends; send it again once the conversation is free",
                                detail: .object(["code": .string("busy_releasing")]))
        #expect(HostConnection.CommandFailed(code: "busy", message: releasing).userText == releasing.userText)
    }

    @Test func aRequestKeepsWhatItDoesAboutTheTerminalThatHasItsConversation() throws {
        let dir = LaunchCandidate(name: "app", path: "/w/app", lastUsed: 0, git: true)
        let take = TakeOver(hold: "h", whenIdle: true)
        let request = LaunchRequest(agent: .claude, candidate: dir, worktree: false, prompt: "go", resume: "6f1e", takeOver: take)
        guard case let .launchStart(_, _, _, _, _, _, resume, takeOver, _, _) = HostConnection.command(request) else {
            Issue.record("not a launch.start"); return
        }
        #expect(resume == "6f1e" && takeOver == take)
        // Kept across a restart of the app, to be sent again as it was.
        let kept = try JSONDecoder().decode(LaunchRequest.self, from: JSONEncoder().encode(request))
        #expect(kept.takeOver == take && kept.same(as: request))
        var other = request
        other.takeOver = TakeOver(hold: "h", interrupt: true)
        #expect(!other.same(as: request))
        // A new conversation has none.
        #expect(LaunchRequest(agent: .claude, candidate: dir, worktree: false, prompt: "go", takeOver: take).takeOver == nil)
        // Why the Mac wouldn't close it reads as it is, whatever the code.
        let refused = MacText("Denrei can't close this session at the Mac; close it there",
                              detail: .object(["code": .string("mac_not_closable")]))
        #expect(HostConnection.CommandFailed(code: "not_allowed", message: refused).userText == refused.userText)
    }

    @Test func pastConversationsOpenAtTheMacCantBePicked() {
        let page = PastConversations(data: .object([
            "conversations": .array([
                .object(["id": .string("a"), "running": .bool(true), "at_mac": .bool(true),
                         "mac": .object(["place": .string("claude_app"), "state": .string("busy")])]),
                .object(["id": .string("b"), "running": .bool(true)]),
                .object(["id": .string("c")]),
                // A terminal the Mac can close for it.
                .object(["id": .string("d"), "running": .bool(true), "at_mac": .bool(true),
                         "mac": .object(["place": .string("terminal"), "state": .string("idle"),
                                         "take_over": .bool(true), "hold": .string("h")])]),
            ]),
        ]))
        #expect(page.conversations.map(\.atMac) == [true, false, false, true])
        #expect(page.conversations.map(\.available) == [false, false, true, true])
        #expect(page.conversations.map(\.mac) == [
            AtMac(place: .claudeApp, state: .busy), nil, nil, AtMac(place: .terminal, state: .idle, hold: "h"),
        ])
        #expect(AtMac.label(page.conversations[0].mac) == String(localized: "Working at the Mac"))
        #expect(AtMac.label(nil) == String(localized: "Open at the Mac"))
    }

    @Test func claudeCodeInTheMacsDenreiTakesSettingsDuringATurn() throws {
        let host = FakeHosts().connection
        host.demo([Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac"}}"#.utf8)], path: .local)
        let turn = try session(claude + #","rc":true,"turn":"running""#, launch: #""held":"daemon""#)
        #expect(turn.takesSettingsAnytime && turn.settingsBlocked(in: host) == nil)
        // A Mac that doesn't say where the conversation is restarts Claude Code for them.
        let older = try session(claude + #","rc":true,"turn":"running""#, launch: #""attach_hint":"claude attach b3""#)
        #expect(!older.takesSettingsAnytime
            && older.settingsBlocked(in: host) == String(localized: "A turn is running. Settings can be changed once it has ended."))
        // Codex waits for the turn.
        let codex = try session(#""id":"codex:019b","agent":"codex","surface":"launched","status":"active","rc":true,"turn":"running""#,
                                launch: #""attach_hint":"codex resume 019b""#)
        #expect(codex.settingsBlocked(in: host) != nil)
    }

    /// A conversation the Mac has open is opened to be read where the Mac can do that: nothing is
    /// closed there, and what was written waits for its composer.
    @Test func oneOpenAtTheMacIsOpenedToBeRead() throws {
        var mac = AtMac(place: .terminal, state: .busy, hold: "h")
        #expect(!mac.opens, "an older Mac: it asks what becomes of the terminal")
        mac.read = true
        var past = PastConversation(id: "6f1e", title: "Fix it", running: true)
        past.atMac = true
        past.mac = mac
        #expect(mac.opens && past.available)
        let dir = LaunchCandidate(name: "app", path: "/w/app", lastUsed: 0, git: true)
        let request = LaunchRequest(agent: .claude, candidate: dir, worktree: false, prompt: "", resume: "6f1e", read: true, draft: "and the docs")
        guard case let .launchStart(_, _, _, prompt, _, _, resume, takeOver, copy, read) = HostConnection.command(request) else {
            Issue.record("a launch.start"); return
        }
        #expect(read && !copy && takeOver == nil && resume == "6f1e" && (prompt ?? "").isEmpty)
        // Kept until answered, and put back in the form as it was.
        let kept = try JSONDecoder().decode(LaunchRequest.self, from: JSONEncoder().encode(request))
        #expect(kept.read && kept.same(as: request) && kept.draft == "and the docs")
        #expect(kept.kept?.conversation.mac?.read == true && kept.kept?.conversation.mac?.copy == false)
        var other = request
        other.read = false
        #expect(!other.same(as: request))
        #expect(!LaunchRequest(agent: .claude, candidate: dir, worktree: false, prompt: "", read: true).read)
    }
}
