import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// Launching sessions from the app (docs/spec/05-protocol.md#launching).
@MainActor
struct LaunchTests {
    func connected(_ hosts: FakeHosts, _ daemon: LoopbackDaemon) {
        let endpoint = daemon.endpoint
        hosts.connection.connect = { host, keys, hello, _ throws(ConnectionError) in
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, at: endpoint)
        }
    }

    nonisolated static func launchEvent(seq: Int, _ fields: String) -> Data {
        Data(#"{"t":"event","s":"","seq":\#(seq),"at":1,"kind":"launch.updated","agent":"claude","path":"/w/r","device":"pad",\#(fields)}"#.utf8)
    }

    @Test func launchesFollowTheWelcomeTheReplayAndLiveEvents() async throws {
        let hosts = FakeHosts()
        let welcome = Data(#"""
            {"t":"welcome","clock":1,"host":{"name":"mac","version":"1"},
             "sessions":[{"id":"claude:r","agent":"claude","cwd":"/w/r","surface":"launched","rc":false,"status":"active",
                          "turn":"idle","launch":{"id":"k9","attach_hint":"claude attach r"}},
                         {"id":"claude:s","agent":"claude","cwd":"/w/r","surface":"launched","rc":false,"status":"active",
                          "turn":"idle","launch":{"id":"k5","attach_hint":"claude attach s"}}],
             "launches":[{"launch":"k1","agent":"claude","path":"/w/r","state":"starting","device":"phone"},
                         {"launch":"k5","agent":"claude","path":"/w/r","state":"starting","device":"phone"},
                         {"launch":"k3","agent":"claude","path":"/w/r","state":"bound","device":"phone","session":"claude:b"}]}
            """#.utf8)
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true,
            replay: [
                // History: no longer active (the welcome doesn't list it), however it last read.
                Self.launchEvent(seq: 1, #""launch":"old","state":"bound","session":"claude:o""#),
                // This device's, not in memory: it started, then ended unseen.
                Self.launchEvent(seq: 1, #""launch":"k6","state":"bound","session":"claude:x""#),
                Self.launchEvent(seq: 2, #""launch":"gone","state":"failed","reason":"not confirmed in time""#),
                // The launch this device sent, whose answer didn't come: its own, and answered.
                Self.launchEvent(seq: 2, #""launch":"ku","state":"failed","reason":"no","command_id":"cu""#),
                Self.launchEvent(seq: 3, #""launch":"k1","state":"starting""#),
                // Older than the welcome's snapshot, which says bound.
                Self.launchEvent(seq: 4, #""launch":"k3","state":"starting""#),
            ],
            afterCaughtUp: [
                Self.launchEvent(seq: 4, #""launch":"k1","state":"bound","session":"claude:n","attach_hint":"claude attach n""#),
                Self.launchEvent(seq: 5, #""launch":"k2","state":"starting""#),
                // Ended, but what it started couldn't be stopped: End stays, to try again.
                Self.launchEvent(seq: 6, #""launch":"k5","state":"ended","session":"claude:s""#),
                Data(#"{"t":"event","s":"claude:s","seq":3,"at":1,"kind":"notice","level":"warn","code":"launch.stop_failed","text":"denrei couldn't stop the Claude session this launch started (x). End tries again; it can also be ended at the PC.","launch":"k5"}"#.utf8),
                // Recent: shown. (One older than a day isn't.)
                Data(#"{"t":"event","s":"","seq":7,"at":\#(Date.now.unixMilliseconds),"kind":"notice","level":"warn","code":"launch.stop_failed","text":"denrei couldn't stop the codex exec this launch started (y).","launch":"k2"}"#.utf8),
                Data(#"{"t":"event","s":"","seq":8,"at":1,"kind":"notice","level":"warn","code":"launch.stop_failed","text":"old"}"#.utf8),
            ],
            ahead: { message in
                switch message["command_id"] {
                case .string("fails"):
                    // This End's stop fails too.
                    return [Data(#"{"t":"event","s":"claude:s","seq":4,"at":1,"kind":"notice","level":"warn","code":"launch.stop_failed","text":"again","launch":"k5"}"#.utf8)]
                case .string("works"):
                    return [
                        Data(#"{"t":"event","s":"claude:s","seq":5,"at":1,"kind":"notice","level":"info","code":"launch.stopped","text":"stopped","launch":"k5"}"#.utf8),
                        Data(#"{"t":"event","s":"","seq":9,"at":1,"kind":"notice","level":"info","code":"launch.stopped","text":"stopped","launch":"k2"}"#.utf8),
                    ]
                default:
                    return []
                }
            })
        connected(hosts, daemon)
        let host = hosts.connection
        host.settledLaunch = SettledLaunch(commandID: "c6", launch: "k6")
        host.unansweredLaunch = UnansweredLaunch(
            request: LaunchRequest(agent: .claude, candidate: LaunchCandidate(name: "r", path: "/w/r", lastUsed: 0, git: false),
                                   worktree: false, prompt: "go"),
            commandID: "cu")
        host.start()
        defer { host.stop() }
        #expect(await eventually { host.hostNotices.count == 1 })
        #expect(host.launches["old"] == nil)
        #expect(host.launches["k6"]?.state == .ended && host.launches["k6"]?.session == "claude:x")
        #expect(host.launches["gone"]?.state == .failed && host.launches["gone"]?.reason?.english == "not confirmed in time")
        #expect(host.unansweredLaunch == nil && host.settledLaunch?.launch == "ku" && host.unseenFailures == ["ku"])
        #expect(host.launches["k1"]?.state == .bound && host.launches["k1"]?.session == "claude:n")
        #expect(host.launches["k1"]?.attachHint == "claude attach n")
        #expect(host.launch(of: "claude:n")?.id == "k1")
        #expect(host.launches["k2"]?.state == .starting && host.launches["k2"]?.device == "pad")
        #expect(host.launches["k3"]?.state == .bound && host.launches["k3"]?.session == "claude:b")
        #expect(host.sessions.count == 2, "host-wide events open no session")
        // Known as starting, but its open session named it: bound, then ended.
        #expect(host.launches["k5"]?.state == .ended && host.launches["k5"]?.session == "claude:s")
        let s = try #require(host.sessions["claude:s"])
        #expect(s.stopFailed(in: host) && s.endable(in: host))
        #expect(s.summary.section == .ended && s.actions(in: host) == [.end, .rename])
        #expect(host.hostNotices.first?.level == .warn && host.hostNotices.first?.launch == "k2")
        #expect(host.stopFailures == ["k5", "k2"])
        // The End's stop failed again: still flagged.
        try await host.send(.sessionEnd(.session("claude:s")), commandID: "fails")
        #expect(s.stopFailed(in: host))
        // Tried again by its launch (the session may have left it).
        try await host.end(session: "claude:s")
        #expect(daemon.commands(on: 0, op: "session.end").last?["launch"] == .string("k5"))
        // Until the Mac says a stop worked: then the launch's notice goes too.
        try await host.send(.sessionEnd(.session("claude:s")), commandID: "works")
        #expect(!s.stopFailed(in: host) && !s.endable(in: host) && host.stopFailures.isEmpty)
        #expect(s.actions(in: host) == [.rename])
        #expect(host.hostNotices.isEmpty)
        // An older Mac's, rc off: not in welcome.launches, yet maybe still running, so End stays.
        #expect(host.launches["k9"] == nil && host.sessions["claude:r"]?.endable(in: host) == true)
    }

    @Test func onlyTheLatestEndedLaunchesAreKept() async throws {
        let hosts = FakeHosts()
        let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1"}}"#.utf8)
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true,
            afterCaughtUp: (0..<60).map { Self.launchEvent(seq: $0 + 1, #""launch":"e\#($0)","state":"ended""#) }
                + [Self.launchEvent(seq: 61, #""launch":"s1","state":"starting""#)])
        connected(hosts, daemon)
        let host = hosts.connection
        host.start()
        defer { host.stop() }
        #expect(await eventually { host.launches["s1"] != nil })
        // Fifty ended, the latest; and the one still starting.
        #expect(host.launches.count == 51)
        #expect(host.launches["e59"] != nil && host.launches["e10"] != nil && host.launches["e9"] == nil)
    }

    @Test func launchCommandsGoOverTheChannel() async throws {
        let hosts = FakeHosts()
        let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1"}}"#.utf8)
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true,
            ahead: { message in
                // A new launch's first event comes before the answer; a stored answer has none.
                if message["op"] == .string("session.end"), message["launch"] == .string("k7") {
                    return [Self.launchEvent(seq: 2, #""launch":"k7","state":"failed","reason":"Workspace not trusted.""#)]
                }
                guard message["op"] == .string("launch.start"), message["command_id"] != .string("retry") else { return [] }
                return [Self.launchEvent(seq: 1, #""launch":"k7","state":"starting""#)]
            }
        ) { message in
            switch message["op"] {
            case .string("launch.candidates"):
                return ["data": .object([
                    "candidates": .array([.object([
                        "name": .string("r"), "path": .string("/w/r"), "last_used": .integer(1765700000123), "git": .bool(true),
                    ])]),
                    "cursor": .string("50"),
                ])]
            case .string("launch.start"):
                return ["data": .object(["launch": .string(message["command_id"] == .string("retry") ? "k8" : "k7")])]
            case .string("session.end") where message["launch"] == .string("nope"):
                return ["ok": .bool(false), "code": .string("no_session")]
            default:
                return nil
            }
        }
        connected(hosts, daemon)
        let host = hosts.connection
        host.start()
        defer { host.stop() }
        #expect(await eventually { host.state == .online })

        let page = try await host.candidates(agent: .claude, query: "", cursor: nil)
        #expect(page.candidates.map(\.path) == ["/w/r"] && page.candidates.first?.git == true && page.cursor == "50")
        let asked = try #require(daemon.commands(on: 0, op: "launch.candidates").first)
        #expect(asked["agent"] == .string("claude") && asked["query"] == nil && asked["cursor"] == nil)
        _ = try await host.candidates(agent: .codex, query: "w", cursor: "50")
        let next = daemon.commands(on: 0, op: "launch.candidates").last
        #expect(next?["query"] == .string("w") && next?["cursor"] == .string("50") && next?["agent"] == .string("codex"))

        // Worktree only for a Git candidate.
        let plain = LaunchCandidate(name: "p", path: "/w/p", lastUsed: 0, git: false)
        var handed = false
        let id = try await host.launch(
            LaunchRequest(agent: .claude, candidate: plain, worktree: true, prompt: "go"), handedOff: { handed = true })
        #expect(id == "k7" && handed)
        #expect(host.launches["k7"]?.state == .starting && host.launches["k7"]?.path == "/w/r")
        let started = try #require(daemon.commands(on: 0, op: "launch.start").first)
        #expect(started["path"] == .string("/w/p") && started["worktree"] == nil && started["prompt"] == .string("go"))
        // Sent again with its command id (its answer was lost): the same command to the Mac.
        let again = LaunchRequest(agent: .claude, candidate: plain, worktree: false, prompt: "")
        let actedAt = Date(timeIntervalSince1970: 1_765_700_000)
        _ = try await host.launch(again, commandID: "retry", sentAt: actedAt, resent: true)
        _ = try await host.launch(again, commandID: "retry", sentAt: actedAt, resent: true)
        let retries = daemon.commands(on: 0, op: "launch.start").filter { $0["command_id"] == .string("retry") }
        #expect(retries.allSatisfy { $0["sent_at"] == .integer(1_765_700_000_000) })
        #expect(retries.count == 2 && retries.allSatisfy { $0["prompt"] == nil })
        // A stored answer for a launch the welcome didn't list, with no event: no longer active.
        #expect(host.launches["k8"]?.state == .ended && host.launches["k8"]?.reason != nil)

        await #expect(throws: HostConnection.CommandFailed.self) { try await host.end(launch: "nope") }
        do {
            try await host.end(launch: "nope")
        } catch {
            #expect(LaunchRefusal.text(error, for: .end) == "The Mac doesn't know that session or launch any more.")
        }
        // A launch started here that failed: kept in view until its reason was seen.
        try await host.end(launch: "k7")
        #expect(host.launches["k7"]?.state == .failed && host.unseenFailures == ["k7"])
        host.sawFailure("k7")
        #expect(host.unseenFailures.isEmpty)
        // Seen, so its failure told again (a replay after a cold start) isn't unseen again.
        try await host.end(launch: "k7")
        #expect(host.unseenFailures.isEmpty)
        try await host.end(session: "claude:n")
        #expect(daemon.commands(on: 0, op: "session.end").last?["s"] == .string("claude:n"), "its launch isn't known")
        // No channel: never handed off, so never sent.
        await host.stop()?.value
        var handedOffline = false
        await #expect(throws: ConnectionError.notConnected) {
            try await host.launch(again, commandID: "offline", handedOff: { handedOffline = true })
        }
        #expect(!handedOffline)
    }

    @Test func anUnansweredLaunchIsKeptPerHost() throws {
        let defaults = try #require(UserDefaults(suiteName: "denrei-test-\(UUID().uuidString)"))
        let request = LaunchRequest(
            agent: .codex, candidate: LaunchCandidate(name: "r", path: "/w/r", lastUsed: 5, git: false),
            worktree: true, prompt: "go")
        #expect(!request.worktree, "only for a Git candidate")
        let kept = UnansweredLaunch(request: request, commandID: "c1")
        UnansweredLaunch.store(kept, UnansweredLaunch.key(host: "h1"), in: defaults)
        let read = try #require(UnansweredLaunch.stored(UnansweredLaunch.key(host: "h1"), in: defaults))
        #expect(read.commandID == "c1" && read.request.agent == .codex && read.request.candidate.path == "/w/r")
        #expect(read.request.prompt == "go" && read.request.candidate.name == "r")
        #expect(abs(read.sentAt.timeIntervalSince(kept.sentAt)) < 0.001, "a retry keeps the time of the action")
        #expect(UnansweredLaunch.stored(UnansweredLaunch.key(host: "h2"), in: defaults) == nil)
        UnansweredLaunch.store(nil, UnansweredLaunch.key(host: "h1"), in: defaults)
        #expect(UnansweredLaunch.stored(UnansweredLaunch.key(host: "h1"), in: defaults) == nil)
        #expect(!HostConnection.fits(LaunchRequest(
            agent: .claude, candidate: request.candidate, worktree: false,
            prompt: String(repeating: "a", count: Channel.maxPlaintext))))
        #expect(HostConnection.fits(request))
        let settled = SettledLaunch(commandID: "c1", refusal: "no", request: request)
        SettledLaunch.store(settled, SettledLaunch.key(host: "h1"), in: defaults)
        #expect(SettledLaunch.stored(SettledLaunch.key(host: "h1"), in: defaults)?.request?.prompt == "go")
        let failed = Launch(id: "k1", agent: .claude, path: "/w/r", worktree: true, state: .failed, device: "phone",
                            reason: MacText("Workspace not trusted."))
        [UnseenFailure].store([UnseenFailure(failed)], UnseenFailure.key(host: "h1"), in: defaults)
        #expect([UnseenFailure].stored(UnseenFailure.key(host: "h1"), in: defaults)?.first?.launch == failed)
        #expect(request.same(as: LaunchRequest(
            agent: .codex, candidate: LaunchCandidate(name: "other", path: "/w/r", lastUsed: 9, git: false),
            worktree: false, prompt: "go")))
        #expect(!request.same(as: LaunchRequest(agent: .codex, candidate: request.candidate, worktree: false, prompt: "gone")))
    }

    @Test func refusalsReadClearly() {
        for code in ["not_found", "bad_request", "unsupported", "stale", "limit", "not_launched", "no_session", "not_allowed",
                     "too_large", "bad_attachment"] {
            for kind in [LaunchRefusal.Kind.candidates, .start, .end] {
                let text = LaunchRefusal.text(HostConnection.CommandFailed(code: code, message: nil), for: kind)
                #expect(!text.contains(code) && !text.isEmpty, "\(code)")
            }
        }
        // A cursor the Mac no longer has isn't about Worktree.
        #expect(LaunchRefusal.text(HostConnection.CommandFailed(code: "bad_request", message: nil), for: .candidates)
            != LaunchRefusal.text(HostConnection.CommandFailed(code: "bad_request", message: nil), for: .start))
        let limit = LaunchRefusal.text(HostConnection.CommandFailed(
            code: "limit", message: MacText("denrei keeps 3 sessions at most; end one first", detail: .object([
                "code": .string("launches_full"), "running": .integer(3),
            ]))), for: .start)
        #expect(limit == "denrei keeps 3 sessions at most. End one first.")
        // An unknown code: the Mac's own words.
        #expect(LaunchRefusal.text(HostConnection.CommandFailed(code: "odd", message: MacText("odd thing")), for: .start) == "The Mac refused: odd thing")
        #expect(LaunchRefusal.advice(
            agent: .claude,
            reason: MacText("Workspace not trusted. Run `claude` in /w/r once and accept the trust prompt, then retry.")) != nil)
        #expect(LaunchRefusal.advice(agent: .claude, reason: MacText("not confirmed in time")) == nil)
        #expect(LaunchRefusal.advice(agent: .codex, reason: MacText("hooks are not trusted")) == nil)
        #expect(LaunchRefusal.advice(agent: .claude, reason: nil) == nil)
    }

    /// What the code says isn't said twice; anything the Mac adds is kept as it wrote it.
    @Test func refusalsKeepWhatTheMacAdds() {
        /// `said`: the code of the Mac's text.
        func text(_ code: String?, _ message: String?, _ said: String? = nil) -> String {
            let detail = said.map { JSONValue.object(["code": .string($0)]) }
            return HostConnection.CommandFailed(code: code, message: message.map { MacText($0, detail: detail) }).userText
        }
        #expect(text("no_session", "unknown session", "unknown_session") == "The Mac doesn't know this session any more.")
        #expect(text("closed", "this request is no longer open", "request_closed") == "This request is no longer open.")
        #expect(text("not_latest", "a newer approval request exists", "newer_approval")
            == "A newer approval request has taken this one's place.")
        // Said beside another code, it adds something.
        #expect(text("closed", "unknown session", "unknown_session") == "This request is no longer open.\n(unknown session)")
        #expect(text("handed_back", "the session now runs without a sandbox, so rc was turned off; answer it at the PC", "unsandboxed_now")
            == "This request went back to the Mac. Answer it at the Mac.\n(the session now runs without a sandbox, so rc was turned off; answer it at the PC)")
        // Without a code, the Mac's words are kept even when the code says as much.
        #expect(text("closed", "this request is no longer open")
            == "This request is no longer open.\n(this request is no longer open)")
        #expect(text("bad_response", nil) == "The Mac didn't say which launch it started.")
        #expect(text("odd", "odd thing") == "The Mac refused: odd thing")
        #expect(text("odd", nil) == "The Mac refused (odd).")
    }

    @Test func aLaunchFormClosedByTheLockComesBackAsItWas() {
        var form = LaunchForm()
        form.prompt = "fix the tests"
        form.agent = .codex
        form.worktrees = ["codex|/w/r": true]
        // Cancelled, or launched: nothing kept.
        #expect(form.kept(locked: false, taken: false) == nil)
        #expect(form.kept(locked: true, taken: true) == nil)
        // A change of the unanswered request, emptied (its photo removed): still a change.
        var editing = LaunchForm()
        editing.editing = true
        let kept = editing.kept(locked: true, taken: false)
        #expect(kept != nil)
        let opened = kept?.given(over: LaunchForm())
        #expect(opened?.editing == true && opened?.prompt == "" && opened?.images.isEmpty == true)
        // What is written in the form as it opens stays.
        var fresh = LaunchForm()
        fresh.prompt = "typed since"
        let back = form.given(over: fresh)
        #expect(back.prompt == "typed since" && back.agent == .codex && back.worktrees["codex|/w/r"] == true)
        #expect(form.given(over: LaunchForm()).prompt == "fix the tests")
    }

    // MARK: Settings

    @Test func settingsGoWithALaunchAndToALaunchedSession() async throws {
        let hosts = FakeHosts()
        let welcome = Data(#"""
            {"t":"welcome","clock":1,"host":{"name":"mac","version":"1"},
             "sessions":[{"id":"claude:r","agent":"claude","cwd":"/w/r","surface":"launched","rc":true,"status":"active",
                          "turn":"idle","launch":{"id":"k9","attach_hint":"claude attach r","settings":{"model":"opus"}}},
                         {"id":"claude:t","agent":"claude","cwd":"/w/r","surface":"terminal","rc":true,"status":"active",
                          "turn":"idle"}]}
            """#.utf8)
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true,
            ahead: { message in
                guard message["op"] == .string("launch.settings") else { return [] }
                // The restart under way, as the Mac tells it.
                return [Data(#"{"t":"event","s":"claude:r","seq":1,"at":1,"kind":"session.updated","id":"claude:r","agent":"claude","cwd":"/w/r","surface":"launched","rc":true,"status":"active","turn":"idle","launch":{"id":"k9","restarting":true,"settings":{"model":"sonnet","effort":"high","mode":"plan"}}}"#.utf8)]
            }
        ) { message in
            switch message["op"] {
            case .string("launch.start"): return ["data": .object(["launch": .string("k7")])]
            case .string("launch.settings") where message["model"] == .string("bad"):
                return ["ok": .bool(false), "code": .string("bad_setting"), "message": .string("not a model name denrei accepts")]
            case .string("launch.settings"): return ["message": .string("restarting")]
            default: return nil
            }
        }
        connected(hosts, daemon)
        let host = hosts.connection
        host.start()
        defer { host.stop() }
        #expect(await eventually { host.state == .online && host.sessions["claude:r"] != nil })

        let candidate = LaunchCandidate(name: "r", path: "/w/r", lastUsed: 0, git: false)
        _ = try await host.launch(LaunchRequest(
            agent: .claude, candidate: candidate, worktree: false, prompt: "",
            settings: LaunchSettings(model: "opus", effort: "high", mode: "plan")))
        let started = try #require(daemon.commands(on: 0, op: "launch.start").first)
        #expect(started["model"] == .string("opus") && started["effort"] == .string("high") && started["mode"] == .string("plan"))
        // Defaults: none of them sent.
        _ = try await host.launch(LaunchRequest(agent: .codex, candidate: candidate, worktree: false, prompt: ""))
        let plain = try #require(daemon.commands(on: 0, op: "launch.start").last)
        #expect(plain["model"] == nil && plain["effort"] == nil && plain["mode"] == nil)

        let session = try #require(host.sessions["claude:r"])
        #expect(session.hasSettings && session.summary.launchSettings == LaunchSettings(model: "opus"))
        #expect(session.settingsBlocked(in: host) == nil)
        #expect(host.sessions["claude:t"]?.hasSettings == false, "only a launched session has settings")

        let message = try await host.change(settings: LaunchSettings(model: "sonnet", effort: "high", mode: "plan"), of: "claude:r")
        #expect(message?.english == "restarting")
        let changed = try #require(daemon.commands(on: 0, op: "launch.settings").last)
        #expect(changed["s"] == .string("claude:r") && changed["model"] == .string("sonnet"))
        #expect(changed["effort"] == .string("high") && changed["mode"] == .string("plan"))
        // While it restarts, nothing more can change.
        #expect(await eventually { session.summary.launchRestarting })
        #expect(session.summary.launchSettings == LaunchSettings(model: "sonnet", effort: "high", mode: "plan"))
        #expect(session.settingsBlocked(in: host) == String(localized: "The session is restarting with the new settings."))

        do {
            try await host.change(settings: LaunchSettings(model: "bad"), of: "claude:r")
            Issue.record("a bad model was taken")
        } catch {
            let text = LaunchRefusal.text(error, for: .settings)
            #expect(text == "The Mac didn't take these settings.\n(not a model name denrei accepts)")
        }
        await host.stop()?.value
        #expect(session.settingsBlocked(in: host) != nil, "not while offline")
    }

    @Test func settingsCanChangeOnlyWhileIdle() async throws {
        let hosts = FakeHosts()
        let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1"}}"#.utf8)
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, answering: true)
        connected(hosts, daemon)
        let host = hosts.connection
        host.start()
        defer { host.stop() }
        #expect(await eventually { host.state == .online })
        func session(turn: String, rc: Bool = true, status: String = "active") throws -> SessionModel {
            let json = #"{"t":"welcome","host":{"name":"mac"},"clock":1,"sessions":[{"id":"claude:a","agent":"claude","cwd":"/w","surface":"launched","rc":\#(rc),"status":"\#(status)","turn":"\#(turn)","launch":{"id":"k1"}}]}"#
            guard case .welcome(let w) = try ServerMessage(json: Data(json.utf8)), let s = w.sessions.first else {
                throw DenreiError.malformed("welcome")
            }
            return SessionModel(summary: s)
        }
        #expect(try session(turn: "idle").settingsBlocked(in: host) == nil)
        #expect(try session(turn: "running").settingsBlocked(in: host)
            == String(localized: "A turn is running. Settings can be changed once it has ended."))
        #expect(try session(turn: "stopping").settingsBlocked(in: host) != nil)
        #expect(try session(turn: "awaiting_approval").settingsBlocked(in: host)
            == String(localized: "An approval is waiting. Settings can be changed once it is answered and the turn has ended."))
        #expect(try session(turn: "idle", rc: false).settingsBlocked(in: host) != nil)
        #expect(try !session(turn: "idle", status: "closed").hasSettings)
    }

    /// Claude Code's models as the Mac lists them.
    private static let claudeCatalog = [("claude-opus-5-5", "Opus 5.5"), ("claude-haiku-5-5", "Haiku 5.5")].map {
        AgentModel(model: $0.0, name: $0.1, efforts: ["low", "medium", "high", "xhigh", "max"])
    }

    @Test func settingsAreCheckedAsTheFormHasThem() {
        // A launch: the defaults, which say "Default".
        var draft = SettingsDraft(agent: .claude, catalog: Self.claudeCatalog)
        #expect(draft.settings == LaunchSettings() && draft.changed && draft.summary == "Default")
        // The Mac's models by their versioned names; no bare aliases.
        #expect(draft.models == ["claude-opus-5-5", "claude-haiku-5-5"] && draft.modelName("claude-opus-5-5") == "Opus 5.5")
        #expect(SettingsDraft(agent: .claude).models.isEmpty, "without the Mac's list: Default and Other… only")
        draft.pick(.named("claude-opus-5-5"))
        draft.effort = "high"
        draft.mode = "plan"
        #expect(draft.settings == LaunchSettings(model: "claude-opus-5-5", effort: "high", mode: "plan"))
        #expect(draft.summary == "Opus 5.5 · High · Plan")
        #expect(draft.efforts == ["low", "medium", "high", "xhigh", "max"] && draft.effortLabel("high") == "High")
        // A model typed in: checked here, as the Mac would.
        draft.pick(.other)
        #expect(draft.settings == nil && draft.modelProblem == nil, "nothing typed yet")
        draft.otherModel = "-rf"
        #expect(draft.settings == nil && draft.modelProblem != nil)
        draft.otherModel = " claude-opus-4-1[1m] "
        #expect(draft.settings?.model == "claude-opus-4-1[1m]" && draft.modelProblem == nil)
        // Read back: a listed model picked by name, any other (an old alias too) typed in and
        // shown as it is.
        let listed = SettingsDraft(agent: .claude, settings: LaunchSettings(model: "claude-haiku-5-5"), catalog: Self.claudeCatalog)
        #expect(listed.model == .named("claude-haiku-5-5") && listed.summary == "Haiku 5.5")
        let typed = SettingsDraft(agent: .claude, settings: LaunchSettings(model: "opus"), catalog: Self.claudeCatalog)
        #expect(typed.model == .other && typed.otherModel == "opus" && typed.summary == "opus")
        #expect(SettingsDraft.summary(LaunchSettings(model: "claude-opus-5-5"), agent: .claude) == "claude-opus-5-5")
        // bypassPermissions is never offered; one set elsewhere would still show.
        #expect(!SettingsDraft(agent: .claude).modes.contains("bypassPermissions"))
        #expect(SettingsDraft(agent: .claude, settings: LaunchSettings(mode: "odd")).modes.last == "odd")

        // Codex: no permission mode, and no way back to a default once set.
        var codex = SettingsDraft(agent: .codex, settings: LaunchSettings(model: "gpt-5.2-codex", effort: "high"),
                                  current: LaunchSettings(model: "gpt-5.2-codex", effort: "high"))
        #expect(!codex.modelDefaultOffered && !codex.effortDefaultOffered)
        #expect(codex.model == .other && codex.settings == LaunchSettings(model: "gpt-5.2-codex", effort: "high"))
        #expect(!codex.changed, "unchanged")
        codex.effort = "xhigh"
        #expect(codex.changed)
        codex.effort = nil
        #expect(codex.settings == nil)
        // Codex's approval mode is sent too.
        codex.mode = "plan"
        codex.effort = "low"
        #expect(codex.settings?.mode == "plan")
        // A Codex session still on its defaults may stay there, or set one.
        let fresh = SettingsDraft(agent: .codex, current: LaunchSettings())
        #expect(fresh.modelDefaultOffered && fresh.effortDefaultOffered && !fresh.changed)
        #expect(SettingsDraft(agent: .codex).efforts == ["minimal", "low", "medium", "high", "xhigh"])
        // At launch, Codex's defaults are always offered.
        #expect(SettingsDraft(agent: .codex, settings: LaunchSettings(effort: "high")).effortDefaultOffered)
    }

    @Test func codexPickersComeFromItsCatalog() {
        let catalog = [
            AgentModel(model: "gpt-a", name: "GPT-A", defaultEffort: "medium",
                       efforts: ["low", "medium", "high", "persistent"]),
            AgentModel(model: "gpt-b", name: "GPT-B", defaultEffort: "low", efforts: ["low", "high", "ultra"]),
        ]
        // Without a catalog: Default and Other…, and the fixed effort list.
        let none = SettingsDraft(agent: .codex)
        #expect(none.models.isEmpty && none.efforts == ["minimal", "low", "medium", "high", "xhigh"])
        #expect(none.defaultEffort == nil)

        // The catalog's models by name; for Default, the first model's levels, none marked.
        var draft = SettingsDraft(agent: .codex, catalog: catalog)
        #expect(draft.models == ["gpt-a", "gpt-b"])
        #expect(draft.modelName("gpt-b") == "GPT-B" && draft.modelName("gpt-typed") == "gpt-typed")
        #expect(draft.efforts == ["low", "medium", "high", "persistent"] && draft.defaultEffort == nil)
        #expect(draft.effortLabel("medium") == "Medium" && draft.effortLabel("persistent") == "Persistent")
        // A model picked: its levels, none marked while Default is offered (the one way to say
        // "default"), and a level shown as it is when there is no name for it.
        draft.pick(.named("gpt-b"))
        #expect(draft.efforts == ["low", "high", "ultra"] && draft.defaultEffort == "low")
        #expect(draft.effortLabel("low") == "Low" && draft.effortLabel("high") == "High")
        #expect(SettingsDraft.effortName("sustained") == "sustained")
        draft.effort = "ultra"
        #expect(draft.settings == LaunchSettings(model: "gpt-b", effort: "ultra"))
        #expect(draft.summary == "GPT-B · Ultra")
        // Another model that doesn't take that level: back to Default.
        draft.pick(.named("gpt-a"))
        #expect(draft.effort == nil)
        draft.effort = "high"
        draft.pick(.named("gpt-b"))
        #expect(draft.effort == "high", "taken by both")
        // A name typed in that the catalog has: its levels; any other: the fixed list. Typing
        // changes no effort: one set stays offered.
        draft.pick(.other)
        draft.otherModel = "gpt-a"
        #expect(draft.efforts == ["low", "medium", "high", "persistent"] && draft.defaultEffort == "medium")
        draft.effort = "persistent"
        draft.otherModel = "gpt-"
        #expect(draft.effort == "persistent" && draft.efforts == ["minimal", "low", "medium", "high", "xhigh", "persistent"])
        // An effort remembered that no model of the catalog lists goes when a model is picked.
        var remembered = SettingsDraft(agent: .codex, settings: LaunchSettings(effort: "sustained"), catalog: catalog)
        #expect(remembered.efforts.last == "sustained")
        remembered.pick(.named("gpt-b"))
        #expect(remembered.effort == nil)

        // A running session can't go back to Default: the model's default instead.
        var running = SettingsDraft(agent: .codex, settings: LaunchSettings(model: "gpt-a", effort: "persistent"),
                                    current: LaunchSettings(model: "gpt-a", effort: "persistent"), catalog: catalog)
        #expect(running.model == .named("gpt-a") && !running.changed)
        running.pick(.named("gpt-b"))
        #expect(running.effort == "low" && running.settings == LaunchSettings(model: "gpt-b", effort: "low"))
        // Without Default, the model's default is marked.
        #expect(running.effortLabel("low") == "Low (model default)" && running.effortLabel("high") == "High")
        // Its model on Default (it had none): the first model's default, not its first level.
        var onDefault = SettingsDraft(agent: .codex, settings: LaunchSettings(effort: "ultra"),
                                      current: LaunchSettings(effort: "ultra"), catalog: catalog)
        onDefault.pick(.named("gpt-a"))
        #expect(onDefault.effort == "medium")
        onDefault.effort = "persistent"
        onDefault.pick(.standard)
        #expect(onDefault.effort == "persistent", "the first model takes it")
        var back = SettingsDraft(agent: .codex, settings: LaunchSettings(model: "gpt-b", effort: "ultra"),
                                 current: LaunchSettings(effort: "ultra"), catalog: catalog)
        back.pick(.standard)
        #expect(back.effort == "medium" && back.defaultEffort == nil)
        // An effort set at the Mac that the model doesn't list is still shown.
        let odd = SettingsDraft(agent: .codex, settings: LaunchSettings(model: "gpt-b", effort: "minimal"), catalog: catalog)
        #expect(odd.efforts == ["low", "high", "ultra", "minimal"])
    }

    /// The pickers start from what the Mac says runs with nothing chosen, and send only what differs.
    @Test func theMacsDefaultsAreShownAsPicked() {
        let catalog = Self.claudeCatalog + [AgentModel(model: "small", name: "Small", defaultEffort: "low", efforts: ["low"])]
        var draft = SettingsDraft(agent: .claude, catalog: catalog)
        #expect(draft.shownModel == .standard && draft.modelDefaultListed && draft.effortDefaultListed && draft.modeDefaultListed)
        draft.awaitsDefaults = true
        #expect(draft.summary == "…" && draft.defaultName == "…")
        draft.awaitsDefaults = false
        draft.defaults = LaunchSettings(model: "claude-opus-5-5", effort: "medium", mode: "auto")
        #expect(draft.shownModel == .named("claude-opus-5-5") && draft.shownEffort == "medium" && draft.shownMode == "auto")
        #expect(!draft.modelDefaultListed && !draft.effortDefaultListed && !draft.modeDefaultListed)
        #expect(draft.summary == "Opus 5.5 · Medium · Auto")
        #expect(draft.settings == LaunchSettings(mode: "auto") && draft.own == LaunchSettings(), "only the mode is named")
        // One changed: the rest stays the Mac's.
        draft.effort = "high"
        #expect(draft.settings == LaunchSettings(effort: "high", mode: "auto") && draft.own == LaunchSettings(effort: "high"))
        draft.effort = "medium"
        #expect(draft.own == LaunchSettings(), "changed back")
        draft.mode = "plan"
        #expect(draft.settings == LaunchSettings(mode: "plan") && draft.own == LaunchSettings(mode: "plan"))
        // The mode picked stays, though the directory's own, said later, is another.
        draft.mode = "auto"
        draft.defaults?.mode = "manual"
        #expect(draft.settings?.mode == "auto")
        draft.mode = nil
        draft.defaults?.mode = "auto"
        // Another model runs with the effort shown, sent along: its own default may be another.
        draft.pick(.named("claude-haiku-5-5"))
        #expect(draft.shownEffort == "medium" && draft.own == LaunchSettings(model: "claude-haiku-5-5", effort: "medium"))
        draft.pick(.named("small"))
        #expect(draft.shownEffort == "low" && draft.own == LaunchSettings(model: "small", effort: "low"))
        draft.pick(.named("claude-opus-5-5"))
        #expect(draft.own == LaunchSettings() && draft.shownEffort == "medium")
        // Remembered from before: what is the default anyway is left to the Mac.
        var old = SettingsDraft(agent: .claude, settings: LaunchSettings(model: "claude-haiku-5-5"), catalog: catalog)
        old.defaults = draft.defaults
        #expect(old.summary == "Haiku 5.5 · Medium · Auto" && !old.effortDefaultListed)
        old = SettingsDraft(agent: .claude, settings: LaunchSettings(model: "claude-opus-5-5", effort: "medium", mode: "auto"),
                            catalog: catalog)
        old.defaults = draft.defaults
        #expect(old.own == LaunchSettings())
        // A default the catalog names otherwise, or doesn't have.
        draft = SettingsDraft(agent: .claude, catalog: catalog)
        draft.defaults = old.defaults
        draft.defaults?.model = "claude-opus-5-5[1m]"
        #expect(draft.shownModel == .named("claude-opus-5-5") && draft.models.count == 3)
        draft.defaults?.model = "claude-opus-6"
        #expect(draft.shownModel == .named("claude-opus-6") && draft.models.last == "claude-opus-6" && draft.modelName("claude-opus-6") == "Opus 6")
        // What it can't say stays Default.
        draft.defaults = LaunchSettings(model: "claude-opus-5-5")
        #expect(draft.effortDefaultListed && draft.shownEffort == nil && !draft.modelDefaultListed)
    }

    /// A conversation that goes on does so in the model it last ran with, not the Mac's default.
    @Test func aPastConversationsModelIsntTheMacsDefault() {
        let catalog = Self.claudeCatalog
        for agent in [Agent.claude, .codex] {
            var draft = SettingsDraft(agent: agent, catalog: catalog, modes: ["manual", "auto"])
            draft.defaults = LaunchSettings(model: "claude-opus-5-5", effort: "medium", mode: "manual")
            draft.continues = true
            #expect(draft.shownModel == .standard && draft.modelDefaultListed, "not known")
            #expect(draft.shownEffort == (agent == .claude ? "medium" : nil))
            // Picked, the Mac's default is named: the conversation's may be another.
            draft.pick(.named("claude-opus-5-5"))
            #expect(draft.settings == LaunchSettings(model: "claude-opus-5-5", effort: "medium", mode: "manual"))
            draft.pick(.standard)
            draft.runs = LaunchSettings(model: "claude-haiku-5-5", effort: "high")
            #expect(draft.shownModel == .named("claude-haiku-5-5") && !draft.modelDefaultListed)
            #expect(draft.shownEffort == (agent == .claude ? "medium" : "high"))
            #expect(draft.settings == LaunchSettings(mode: "manual"), "it goes on as it was")
        }
    }

    /// The mode sent is one the form shows.
    @Test func aModeTheFormDoesntShowIsntSent() {
        var draft = SettingsDraft(agent: .codex)
        draft.defaults = LaunchSettings(mode: "manual")
        #expect(draft.modes.isEmpty && draft.settings == LaunchSettings())
        draft.listedModes = ["manual", "auto"]
        #expect(draft.settings == LaunchSettings(mode: "manual"))
    }

    /// A session's pickers start from what it runs with.
    @Test func aSessionsPickersShowWhatItRunsWith() {
        let catalog = [AgentModel(model: "gpt-a", name: "GPT-A", defaultEffort: "medium", efforts: ["low", "medium", "high"]),
                       AgentModel(model: "gpt-b", name: "GPT-B", defaultEffort: "low", efforts: ["low"])]
        let none = LaunchSettings()
        var draft = SettingsDraft(agent: .codex, settings: none, current: none, catalog: catalog)
        draft.runs = LaunchSettings(model: "gpt-a", effort: "high", mode: "manual")
        draft.defaults = LaunchSettings(model: "gpt-b", effort: "low", mode: "manual")
        #expect(draft.shownModel == .named("gpt-a") && draft.shownEffort == "high" && !draft.changed)
        draft.pick(.named("gpt-b"))
        #expect(draft.settings == LaunchSettings(model: "gpt-b", effort: "low") && draft.changed)
        draft.pick(.named("gpt-a"))
        #expect(!draft.changed && draft.shownEffort == "high")
        // Codex keeps what was set: the Mac's default is sent by its name, and nothing says Default.
        let set = LaunchSettings(model: "gpt-a", effort: "high")
        draft = SettingsDraft(agent: .codex, settings: set, current: set, catalog: catalog)
        draft.defaults = LaunchSettings(model: "gpt-b", effort: "low", mode: "manual")
        draft.pick(.named("gpt-b"))
        #expect(draft.settings == LaunchSettings(model: "gpt-b", effort: "low") && !draft.modelDefaultListed)
        // An effort that isn't known isn't made up.
        let model = LaunchSettings(model: "gpt-a")
        draft = SettingsDraft(agent: .codex, settings: model, current: model, catalog: catalog)
        draft.defaults = LaunchSettings(model: "gpt-b", effort: "low", mode: "manual")
        #expect(draft.shownEffort == nil && draft.effortDefaultListed && !draft.changed)
        // Claude Code goes back to the Mac's own.
        draft = SettingsDraft(agent: .claude, settings: set, current: set, catalog: catalog)
        draft.defaults = LaunchSettings(model: "gpt-b", effort: "low")
        #expect(!draft.changed && !draft.modelDefaultListed && !draft.effortDefaultListed)
        draft.pick(.named("gpt-b"))
        #expect(draft.settings == LaunchSettings() && draft.changed)
        // Changed meanwhile, on another device.
        draft.follow(LaunchSettings(effort: "low"), from: set)
        draft = SettingsDraft(agent: .claude, settings: set, current: set, catalog: catalog)
        draft.runs = LaunchSettings(model: "gpt-a", effort: "high")
        draft.follow(none, from: set)
        #expect(draft.shownModel == .named("gpt-a") && draft.settings == none && !draft.changed)
    }

    @Test func aCatalogThatComesLaterIsTaken() {
        let catalog = [AgentModel(model: "gpt-a", name: "GPT-A", defaultEffort: "low", efforts: ["low", "persistent"])]
        // Remembered from the last launch before the catalog came: typed in, until it comes.
        var draft = SettingsDraft(agent: .codex, settings: LaunchSettings(model: "gpt-a", effort: "high"))
        #expect(draft.model == .other && draft.otherModel == "gpt-a" && draft.summary == "gpt-a · High")
        draft.use(catalog)
        #expect(draft.model == .named("gpt-a") && draft.otherModel.isEmpty)
        // The effort stays, shown although the model doesn't list it.
        #expect(draft.effort == "high" && draft.efforts == ["low", "persistent", "high"])
        #expect(draft.settings == LaunchSettings(model: "gpt-a", effort: "high") && draft.summary == "GPT-A · High")
        // A model picked that a later catalog doesn't have stays picked.
        draft.use([])
        #expect(draft.model == .named("gpt-a") && draft.models == ["gpt-a"])
        #expect(draft.efforts == ["minimal", "low", "medium", "high", "xhigh"])
        // One being typed in when the catalog comes stays typed in, its field with it.
        var typing = SettingsDraft(agent: .codex)
        typing.pick(.other)
        typing.otherModel = "gpt-a"
        typing.use(catalog)
        #expect(typing.model == .other && typing.otherModel == "gpt-a")
        #expect(typing.efforts == ["low", "persistent"] && typing.settings == LaunchSettings(model: "gpt-a"))
        // Other… keeps the effort until a model is typed in.
        var other = SettingsDraft(agent: .codex, settings: LaunchSettings(model: "gpt-a", effort: "persistent"),
                                  catalog: catalog)
        other.pick(.other)
        #expect(other.effort == "persistent" && other.otherModel.isEmpty)
        other.otherModel = "gpt-a"
        #expect(other.settings == LaunchSettings(model: "gpt-a", effort: "persistent"))
        // Claude Code: its Default model has its fixed levels, whatever the list's first model.
        let claude = SettingsDraft(agent: .claude, catalog: Self.claudeCatalog)
        #expect(claude.efforts == ["low", "medium", "high", "xhigh", "max"] && claude.defaultEffort == nil)
        #expect(SettingsDraft.summary(LaunchSettings(model: "gpt-a"), agent: .codex, catalog: catalog) == "GPT-A")
    }

    /// Model and Effort doesn't show the mode: one changed meanwhile isn't put back by Apply.
    @Test func modelAndEffortTakesAModeChangedMeanwhile() {
        let before = LaunchSettings(model: "opus", mode: "acceptEdits"), now = LaunchSettings(model: "opus", mode: "manual")
        var edited = SettingsDraft(agent: .claude, settings: before, current: before)
        edited.effort = "high"
        edited.follow(now, from: before)
        #expect(edited.settings == LaunchSettings(model: "opus", effort: "high", mode: "manual") && edited.changed)
        var untouched = SettingsDraft(agent: .claude, settings: before, current: before)
        untouched.follow(now, from: before)
        #expect(untouched.settings == now && !untouched.changed)
    }

    /// Only what is changed in Model and Effort is meant to change: the rest is the session's, which
    /// another device may be changing.
    @Test func whatIsntChangedIsKept() {
        let catalog = [AgentModel(model: "opus", name: "Opus", efforts: ["low", "high"]), AgentModel(model: "sonnet", name: "Sonnet", efforts: ["low", "high"])]
        let before = LaunchSettings(model: "opus", effort: "low", mode: "acceptEdits")
        var draft = SettingsDraft(agent: .claude, settings: before, current: before, catalog: catalog)
        draft.effort = "high"
        #expect(draft.kept == [.mode, .model])
        // Another device picks another model: the sheet shows it, with the level picked here.
        draft.follow(LaunchSettings(model: "sonnet", effort: "low", mode: "manual"), from: before)
        #expect(draft.settings == LaunchSettings(model: "sonnet", effort: "high", mode: "manual"))
        #expect(draft.kept == [.mode, .model])
        var other = SettingsDraft(agent: .claude, settings: before, current: before, catalog: catalog)
        other.pick(.named("sonnet"))
        #expect(other.kept == [.mode], "the level goes with the model it is for")
    }

    @Test func theLastSettingsAreRememberedPerAgent() throws {
        let defaults = try #require(UserDefaults(suiteName: "denrei-test-\(UUID().uuidString)"))
        #expect(LaunchSettings.remembered(for: .claude, in: defaults) == LaunchSettings())
        LaunchSettings.remember(LaunchSettings(model: "opus", mode: "plan"), for: .claude, in: defaults)
        // The agent picked, too.
        #expect(LastAgent.read(in: defaults) == .claude)
        LastAgent.picked(.codex, in: defaults)
        #expect(LastAgent.read(in: defaults) == .codex)
        LastAgent.picked("another", in: defaults)
        #expect(LastAgent.read(in: defaults) == .claude)
        LaunchSettings.remember(LaunchSettings(effort: "high"), for: .codex, in: defaults)
        #expect(LaunchSettings.remembered(for: .claude, in: defaults) == LaunchSettings(model: "opus", mode: "plan"))
        #expect(LaunchSettings.remembered(for: .codex, in: defaults) == LaunchSettings(effort: "high"))
        LaunchSettings.remember(LaunchSettings(), for: .claude, in: defaults)
        #expect(LaunchSettings.remembered(for: .claude, in: defaults) == LaunchSettings())

        // An unanswered launch keeps its settings, and is the same one only with them.
        let candidate = LaunchCandidate(name: "r", path: "/w/r", lastUsed: 0, git: false)
        let request = LaunchRequest(agent: .claude, candidate: candidate, worktree: false, prompt: "go",
                                    settings: LaunchSettings(model: "opus", effort: "max", mode: "auto"))
        UnansweredLaunch.store(UnansweredLaunch(request: request, commandID: "c"), "k", in: defaults)
        #expect(UnansweredLaunch.stored("k", in: defaults)?.request == request)
        #expect(!request.same(as: LaunchRequest(agent: .claude, candidate: candidate, worktree: false, prompt: "go")))
        if case let .launchStart(_, _, _, _, _, settings, _, _, _, _) = HostConnection.command(request) {
            #expect(settings == request.settings)
        } else {
            Issue.record("not a launch.start")
        }
        // Kept by the lock with the rest of the form.
        var form = LaunchForm()
        form.settings = ["codex": SettingsDraft(agent: .codex, settings: LaunchSettings(effort: "low"))]
        #expect(form.given(over: LaunchForm()).settings["codex"]?.effort == "low")
    }

    @Test func settingsRefusalsReadClearly() {
        func text(_ code: String, _ message: String?, _ said: String? = nil) -> String {
            let detail = said.map { JSONValue.object(["code": .string($0)]) }
            return LaunchRefusal.text(
                HostConnection.CommandFailed(code: code, message: message.map { MacText($0, detail: detail) }), for: .settings)
        }
        #expect(text("busy", "a turn is running; change the settings when it is idle", "busy_turn")
            == "The settings can't be changed right now.\n(a turn is running; change the settings when it is idle)")
        #expect(text("not_launched", "only sessions launched from a device have settings to change", "settings_not_launched")
            == "Only sessions started from the app have settings to change here.")
        #expect(text("bad_setting", nil) == "The Mac didn't take these settings.")
        #expect(text("no_session", "unknown session", "unknown_session") == "The Mac doesn't know that session or launch any more.")
        #expect(LaunchRefusal.Kind(.launchSettings(session: "s", settings: LaunchSettings())) == .settings)
    }
}
