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
        #expect(host.launches["gone"]?.state == .failed && host.launches["gone"]?.reason == "not confirmed in time")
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
        #expect(host.hostNotices.isEmpty)
        // Disconnected (rc off), so not in welcome.launches, yet still running: End stays.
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
        #expect(daemon.commands(on: 0, op: "session.end").last?["s"] == .string("claude:n"))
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
                            reason: "Workspace not trusted.")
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
            code: "limit", message: "3 launched sessions are already running; end one first"), for: .start)
        #expect(limit.contains("3 launched sessions"))
        // An unknown code: the Mac's own words.
        #expect(LaunchRefusal.text(HostConnection.CommandFailed(code: "odd", message: "odd thing"), for: .start) == "The Mac refused: odd thing")
        #expect(LaunchRefusal.advice(
            agent: .claude,
            reason: "Workspace not trusted. Run `claude` in /w/r once and accept the trust prompt, then retry.") != nil)
        #expect(LaunchRefusal.advice(agent: .claude, reason: "not confirmed in time") == nil)
        #expect(LaunchRefusal.advice(agent: .codex, reason: "hooks are not trusted") == nil)
        #expect(LaunchRefusal.advice(agent: .claude, reason: nil) == nil)
    }

    /// What the code says isn't said twice; anything the Mac adds is kept as it wrote it.
    @Test func refusalsKeepWhatTheMacAdds() {
        func text(_ code: String?, _ message: String?) -> String {
            HostConnection.CommandFailed(code: code, message: message).userText
        }
        #expect(text("no_session", "unknown session") == "The Mac doesn't know this session any more.")
        #expect(text("closed", "this request is no longer open") == "This request is no longer open.")
        #expect(text("not_latest", "a newer approval request exists")
            == "A newer approval request has taken this one's place.")
        // Said beside another code, it adds something.
        #expect(text("closed", "unknown session") == "This request is no longer open.\n(unknown session)")
        #expect(text("handed_back", "the session now runs without a sandbox")
            == "This request went back to the Mac. Answer it at the Mac.\n(the session now runs without a sandbox)")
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
}
