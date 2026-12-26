import CryptoKit
import Foundation
import Synchronization
import Testing

@testable import DenreiKit

@Suite struct PairingLinkTests {
    let hostKey = P256.Signing.PrivateKey().publicKey
    let boxKey = P256.KeyAgreement.PrivateKey().publicKey
    let ticket = Data(repeating: 7, count: 32)

    func link(
        v: String = "2", host: String? = nil, hk: String? = nil, bk: String? = nil, t: String? = nil
    ) -> String {
        "denrei://pair?v=\(v)&host=\(host ?? KeyID(publicKey: hostKey).text)"
            + "&hk=\(hk ?? Base64URL.encode(hostKey.sec1))&bk=\(bk ?? Base64URL.encode(boxKey.x963Representation))"
            + "&t=\(t ?? Base64URL.encode(ticket))"
    }

    @Test func parsesALink() throws {
        let l = try PairingLink(" " + link() + "&g=e30.AAAA\n")
        #expect(l.grant == Signed(body: "e30", sig: "AAAA"))
        #expect(try PairingLink(link()).grant == nil)
        #expect(l.hostID == KeyID(publicKey: hostKey))
        #expect(l.hostKey.sec1 == hostKey.sec1)
        #expect(l.boxKey.x963Representation == boxKey.x963Representation)
        #expect(l.ticket == ticket)
        #expect(l.pairingTag == LocalTags.pairing(ticket: ticket))
        // Keys travel uncompressed only.
        #expect(throws: PairingLink.ParseError.invalid("bk")) {
            try PairingLink(link(bk: Base64URL.encode(boxKey.compressedRepresentation)))
        }
        #expect(throws: PairingLink.ParseError.invalid("hk")) {
            try PairingLink(link(hk: Base64URL.encode(hostKey.compressedRepresentation)))
        }
        // The box key is a key of its own.
        #expect(throws: PairingLink.ParseError.invalid("bk")) {
            try PairingLink(link(bk: Base64URL.encode(hostKey.sec1)))
        }
    }

    @Test func rejectsBadLinks() {
        let other = P256.Signing.PrivateKey().publicKey
        let cases: [(String, PairingLink.ParseError)] = [
            ("https://pair?v=2", .notAPairingLink),
            ("denrei://other?v=2", .notAPairingLink),
            (link(v: "1"), .unsupportedVersion),
            (link(v: "3"), .unsupportedVersion),
            (link().replacingOccurrences(of: "&t=", with: "&x="), .missing("t")),
            (link().replacingOccurrences(of: "&bk=", with: "&x="), .missing("bk")),
            (link() + "&g=later", .invalid("g")),
            (link(host: KeyID(publicKey: other).text), .hostMismatch),
            (link(host: "nope"), .invalid("host")),
            (link(hk: "AAAA"), .invalid("hk")),
            (link(bk: "AAAA"), .invalid("bk")),
            (link(bk: Base64URL.encode(Data([4]) + Data(repeating: 1, count: 64))), .invalid("bk")),
            (link(t: Base64URL.encode(Data(count: 31))), .invalid("t")),
            (link(t: "not+base64"), .invalid("t")),
            (link() + "&v=2", .invalid("v")),
        ]
        for (text, error) in cases {
            #expect(throws: error, "\(text)") { try PairingLink(text) }
        }
    }
}

@Suite(.timeLimit(.minutes(1))) struct InboxTests {
    @Test func pushWaitsForRoom() async throws {
        let inbox = Inbox<Data>(maxCount: 2, maxBytes: 100, size: \.count)
        #expect(await inbox.push(Data(count: 10)))
        #expect(await inbox.push(Data(count: 10)))
        let third = Task { await inbox.push(Data(count: 10)) }
        try await Task.sleep(for: .milliseconds(50))
        #expect(try await inbox.next().count == 10, "reading makes room")
        #expect(await third.value)
        // Past the byte bound, but a single item always fits.
        let big = Inbox<Data>(maxCount: 10, maxBytes: 100, size: \.count)
        #expect(await big.push(Data(count: 500)))
        let blocked = Task { await big.push(Data(count: 1)) }
        try await Task.sleep(for: .milliseconds(50))
        big.finish(.closed)
        #expect(await blocked.value == false, "ending the source wakes the writer")
        #expect(try await big.next().count == 500, "items that arrived first are still read")
        await #expect(throws: ConnectionError.closed) { try await big.next() }
    }

    @Test func aCancelledReaderTakesNothing() async throws {
        let inbox = Inbox<Int>()
        inbox.append(1)
        let reader = Task { () async throws(ConnectionError) -> Int in
            withUnsafeCurrentTask { $0?.cancel() }
            return try await inbox.next()
        }
        await #expect(throws: ConnectionError.closed) { try await reader.value }
        #expect(try await inbox.next() == 1, "the waiting item stays")
    }

    @Test func aCancelledReadEnds() async throws {
        let inbox = Inbox<Int>()
        let reader = Task { () async throws(ConnectionError) -> Int in try await inbox.next() }
        try await Task.sleep(for: .milliseconds(20))
        reader.cancel()
        await #expect(throws: ConnectionError.closed) { try await reader.value }
        inbox.append(1)
        #expect(try await inbox.next() == 1, "the inbox itself goes on")
    }
}

@Suite(.timeLimit(.minutes(1))) struct WriteQueueTests {
    @Test func flushWaitsOnlyForEarlierFrames() async throws {
        let q = WriteQueue(maxCount: 10, maxBytes: 100)
        try await q.flush()  // nothing queued
        #expect(q.enqueue(bytes: 1) && q.enqueue(bytes: 1))
        let flush = Task { try await q.flush() }
        try await Task.sleep(for: .milliseconds(20))
        #expect(q.enqueue(bytes: 1), "queued after the flush began")
        q.written(bytes: 1)
        q.written(bytes: 1)
        try await flush.value
    }

    @Test func flushHonorsCancellationAndTheEnd() async throws {
        let q = WriteQueue(maxCount: 10, maxBytes: 100)
        #expect(q.enqueue(bytes: 1))
        let cancelled = Task { try await q.flush() }
        try await Task.sleep(for: .milliseconds(20))
        cancelled.cancel()
        await #expect(throws: ConnectionError.closed) { try await cancelled.value }
        let ended = Task { try await q.flush() }
        try await Task.sleep(for: .milliseconds(20))
        q.finish(.disconnected)
        await #expect(throws: ConnectionError.disconnected) { try await ended.value }
        await #expect(throws: ConnectionError.disconnected) { try await q.flush() }
    }

    @Test func isBounded() {
        let q = WriteQueue(maxCount: 2, maxBytes: 100)
        #expect(q.enqueue(bytes: 10) && q.enqueue(bytes: 10))
        #expect(!q.enqueue(bytes: 10))
        let b = WriteQueue(maxCount: 10, maxBytes: 100)
        #expect(b.enqueue(bytes: 60) && !b.enqueue(bytes: 60))
    }

    @Test func blockedTimeIsNotSilence() {
        let start = ContinuousClock.now
        var h = Hearing(last: start)
        #expect(!h.isSilent(now: start + .seconds(44), limit: .seconds(45)))
        #expect(h.isSilent(now: start + .seconds(45), limit: .seconds(45)))
        h.blocked = true
        #expect(!h.isSilent(now: start + .seconds(600), limit: .seconds(45)))
        #expect(h.silentAt(limit: .seconds(45)) == nil)
        // Bytes keep coming, but a frame must still arrive whole within the limit.
        h = Hearing(last: start + .seconds(40), frameStart: start)
        #expect(h.isSilent(now: start + .seconds(45), limit: .seconds(45)))
    }
}

@Suite struct AckStateTests {
    @Test func acknowledgesAfter32Records() {
        var ack = AckState()
        #expect(ack.received(recordBytes: 100) == .startTimer)
        for _ in 2..<32 { #expect(ack.received(recordBytes: 100) == .none) }
        #expect(ack.received(recordBytes: 100) == .ackNow)
        ack.sent()
        #expect(!ack.pending)
        #expect(ack.received(recordBytes: 100) == .startTimer)
    }

    @Test func acknowledgesAfter1MiB() {
        var ack = AckState()
        #expect(ack.received(recordBytes: 600 * 1024) == .startTimer)
        #expect(ack.received(recordBytes: 424 * 1024) == .ackNow)
    }

    @Test func anySendCarriesTheAck() {
        var ack = AckState()
        _ = ack.received(recordBytes: 10)
        #expect(ack.pending)
        ack.sent()
        #expect(!ack.pending && ack.records == 0 && ack.bytes == 0)
    }
}

@Suite struct MessageTests {
    func json(_ value: some Encodable) throws -> [String: Any] {
        try JSONSerialization.jsonObject(with: JSONEncoder().encode(value)) as! [String: Any]
    }

    @Test func helloEncoding() throws {
        let hello = Hello(
            app: .init(version: "1.0.0", build: 12), resume: .init(host: 4, sessions: ["claude:a": 812]),
            history: 200, clock: Date(timeIntervalSince1970: 1765700000.123))
        let j = try json(hello)
        #expect(j["t"] as? String == "hello")
        #expect(j["clock"] as? Int64 == 1765700000123)
        #expect((j["app"] as? [String: Any])?["build"] as? Int == 12)
        let resume = j["resume"] as? [String: Any]
        #expect(resume?["host"] as? Int == 4)
        #expect((resume?["sessions"] as? [String: Int]) == ["claude:a": 812])
        #expect((j["want"] as? [String: Int]) == ["history": 200])
    }

    @Test func commandEncoding() throws {
        let at = Date(timeIntervalSince1970: 5)
        let c = Command(.approvalDecide(session: "claude:x", n: 2, decision: .allowSession), id: "1", commandID: "c1", sentAt: at)
        let j = try json(c)
        #expect(j as NSDictionary == [
            "t": "cmd", "id": "1", "command_id": "c1", "sent_at": 5000, "op": "approval.decide",
            "s": "claude:x", "n": 2, "decision": "allow_session",
        ] as NSDictionary)
        let p = try json(Command(.promptSend(session: "codex:y", text: "hi"), id: nil, commandID: "c2", sentAt: at))
        #expect(p as NSDictionary == [
            "t": "cmd", "command_id": "c2", "sent_at": 5000, "op": "prompt.send", "s": "codex:y", "text": "hi",
        ] as NSDictionary)
        #expect(try json(Command(.turnStop(session: "s")))["op"] as? String == "turn.stop")
        #expect(try json(Command(.sessionRcOff(session: "s")))["op"] as? String == "session.rc_off")
        #expect(try json(Command(.sessionRename(session: "s", label: "l")))["label"] as? String == "l")
    }

    @Test func commandIDsAreUUIDv7() throws {
        let at = Date(timeIntervalSince1970: 1765700000.123)
        let id = UUIDv7.make(at: at)
        #expect(UUID(uuidString: id) != nil && id == id.lowercased())
        let hex = id.replacingOccurrences(of: "-", with: "")
        #expect(UInt64(hex.prefix(12), radix: 16) == 1765700000123)
        #expect(hex[hex.index(hex.startIndex, offsetBy: 12)] == "7")
        #expect("89ab".contains(hex[hex.index(hex.startIndex, offsetBy: 16)]))
        #expect(UUIDv7.make() != UUIDv7.make())
    }

    func decode(_ text: String) throws -> ServerMessage { try ServerMessage(json: Data(text.utf8)) }

    @Test func welcome() throws {
        let msg = try decode("""
            {"t":"welcome","host":{"name":"mac","version":"0.1.0","agents":{"claude":"2.1"}},"clock":7,
             "sessions":[{"id":"claude:a","agent":"claude","cwd":"/w","surface":"terminal","rc":true,
                          "status":"active","turn":"awaiting_approval","synced":true,"queue":1,"last_seq":9,
                          "launch":{"attach_hint":"claude attach a"},"future":1},
                         {"agent":"claude"}],
             "gaps":{"claude:a":"truncated"},"later":true}
            """)
        guard case .welcome(let w) = msg else { Issue.record("not welcome"); return }
        #expect(w.host.name == "mac" && w.host.agents == ["claude": "2.1"] && w.clock == 7)
        #expect(w.host.discoveryKey == nil)
        #expect(w.sessions.count == 1, "a summary without an id is skipped")
        let s = try #require(w.sessions.first)
        #expect(s.id == "claude:a" && s.agent == .claude && s.turn == .awaitingApproval && s.rc && s.queue == 1)
        #expect(s.lastSeq == 9 && s.attachHint == "claude attach a" && s.label == nil)
        #expect(w.gaps == ["claude:a": "truncated"])
    }

    @Test func launching() throws {
        guard case .welcome(let bare) = try decode(#"{"t":"welcome","host":{"name":"mac","version":"1"},"clock":1}"#) else {
            Issue.record("not welcome"); return
        }
        #expect(bare.launches.isEmpty, "absent when there are none")
        guard case .welcome(let w) = try decode("""
            {"t":"welcome","host":{"name":"mac","version":"1"},"clock":1,
             "sessions":[{"id":"claude:n","agent":"claude","surface":"launched","launch":{"id":"k3","attach_hint":"claude attach n"}}],
             "launches":[{"launch":"k3","agent":"claude","path":"/w/r","worktree":true,"state":"bound","device":"phone",
                          "session":"claude:n","attach_hint":"claude attach n","later":1},
                         {"launch":"k4","agent":"codex","path":"/w/s","state":"starting","device":"pad"},
                         {"agent":"codex"}]}
            """) else { Issue.record("not welcome"); return }
        #expect(w.launches.count == 2, "one without an id is skipped")
        #expect(w.launches[0] == Launch(
            id: "k3", agent: .claude, path: "/w/r", worktree: true, state: .bound, device: "phone",
            session: "claude:n", attachHint: "claude attach n"))
        #expect(w.launches[0].active && w.launches[1].active && w.launches[1].state == .starting && !w.launches[1].worktree)
        #expect(w.sessions.first?.launchID == "k3" && w.sessions.first?.surface == .launched)

        guard case .event(let e) = try decode(#"""
            {"t":"event","s":"","seq":5,"at":10,"kind":"launch.updated","launch":"k4","agent":"codex","path":"/w/s",
             "state":"failed","device":"pad","reason":"not confirmed in time","detail":{"code":"not_confirmed"},"command_id":"c4"}
            """#), case .launchUpdated(let l) = e.body
        else { Issue.record("launch.updated"); return }
        #expect(e.s.isEmpty && l.id == "k4" && l.state == .failed && l.reason?.english == "not confirmed in time" && !l.active)
        #expect(l.reason?.code == "not_confirmed")
        #expect(l.commandID == "c4")
        guard case .event(let n) = try decode(#"""
            {"t":"event","s":"","seq":7,"at":10,"kind":"notice","level":"info","code":"launch.stopped","text":"stopped","launch":"k4"}
            """#), case .notice(let level, let code, _, let launch, _) = n.body
        else { Issue.record("notice"); return }
        #expect(level == .info && code == "launch.stopped" && launch == "k4")
        guard case .event(let odd) = try decode(#"{"t":"event","s":"","seq":6,"at":10,"kind":"launch.updated","state":"x"}"#),
              case .unknown = odd.body
        else { Issue.record("a launch.updated without an id is unknown"); return }

        let page = LaunchCandidates(data: .object([
            "candidates": .array([
                .object(["name": .string("r"), "path": .string("/w/r"), "last_used": .integer(1765700000123), "git": .bool(true)]),
                .object(["path": .string("/w/plain")]),
                .object(["name": .string("no path")]),
            ]),
            "cursor": .string("50"),
        ]))
        #expect(page.candidates == [
            LaunchCandidate(name: "r", path: "/w/r", lastUsed: 1765700000123, git: true),
            LaunchCandidate(name: "plain", path: "/w/plain", lastUsed: 0, git: false),
        ])
        #expect(page.cursor == "50")
        #expect(LaunchCandidates(data: .object(["candidates": .array([])])) == LaunchCandidates(data: nil))
    }

    @Test func launchSettingsAreReadAndChecked() throws {
        #expect(LaunchSettings(json: nil).isDefault)
        #expect(LaunchSettings(json: .object(["model": .string("opus"), "effort": .number(3), "mode": .string("plan")]))
            == LaunchSettings(model: "opus", mode: "plan"))
        for good in ["opus", "gpt-5.2-codex", "claude-opus-4-1[1m]", "a:b_c", String(repeating: "a", count: 64)] {
            #expect(LaunchSettings.validModel(good), "\(good)")
        }
        for bad in ["", "-opus", "op us", "opus;", "モデル", String(repeating: "a", count: 65)] {
            #expect(!LaunchSettings.validModel(bad), "\(bad)")
        }
        #expect(!LaunchSettings.modes(.claude).contains("bypassPermissions") && LaunchSettings.modes(.codex).isEmpty)
        #expect(LaunchSettings.efforts(.codex) == ["minimal", "low", "medium", "high", "xhigh"])
    }

    @Test func catalogModelsAreRead() throws {
        for good in ["low", "persistent", "x-1_2", String(repeating: "a", count: 32)] {
            #expect(LaunchSettings.validEffort(good), "\(good)")
        }
        for bad in ["", "-x", "High", "a b", "a\"", "a.b", "é", String(repeating: "a", count: 33)] {
            #expect(!LaunchSettings.validEffort(bad), "\(bad)")
        }
        let data: JSONValue = .object(["models": .array([
            .object(["model": .string("gpt-a"), "name": .string("GPT-A"), "default_effort": .string("medium"),
                     "efforts": .array([.string("low"), .string("medium"), .string("BAD"), .number(1), .string("low"),
                                        .string("persistent")])]),
            // No name: the model is shown; a default not among its levels is dropped.
            .object(["model": .string("gpt-b"), "name": .string(" "), "default_effort": .string("max"),
                     "efforts": .array([.string("low")])]),
            .object(["model": .string("-x"), "name": .string("flag")]),
            .object(["name": .string("no model")]),
            .string("odd"),
            .object(["model": .string("gpt-a"), "name": .string("again")]),
            .object(["model": .string("gpt-c")]),
        ])])
        #expect(AgentModel.list(data: data) == [
            AgentModel(model: "gpt-a", name: "GPT-A", defaultEffort: "medium", efforts: ["low", "medium", "persistent"]),
            AgentModel(model: "gpt-b", name: "gpt-b", efforts: ["low"]),
            AgentModel(model: "gpt-c", name: "gpt-c"),
        ])
        #expect(AgentModel.list(data: nil).isEmpty)
        #expect(AgentModel.list(data: .object(["models": .string("x")])).isEmpty)
        // The default mark: only the first model marked keeps it; anything but true is none.
        let marked = AgentModel.list(data: .object(["models": .array([
            .object(["model": .string("a"), "default": .string("yes")]),
            .object(["model": .string("b"), "default": .bool(true)]),
            .object(["model": .string("c"), "default": .bool(true)]),
        ])]))
        #expect(marked.map(\.isDefault) == [false, true, false])
        #expect(AgentModel.defaultModel(in: marked)?.model == "b")
        #expect(AgentModel.defaultModel(in: []) == nil)
        #expect(try json(Command(.launchModels(agent: .codex), id: "1", commandID: "c", sentAt: Date(timeIntervalSince1970: 5)))
            as NSDictionary == ["t": "cmd", "id": "1", "command_id": "c", "sent_at": 5000, "op": "launch.models",
                                "agent": "codex"] as NSDictionary)
        #expect(Command.Op.launchModels(agent: .codex).channelOnly && Command.channelOnlyOps.contains("launch.models"))
    }

    @Test func slashCommandsAreReadLeniently() throws {
        let data = JSONValue.object(["commands": .array([
            .object(["name": .string("a"), "run": .string("agent")]),
            .object(["name": .string("b"), "run": .string("later"), "kind": .string("skill")]),
            .object(["name": .string("a"), "run": .string("daemon")]),
            .object(["run": .string("agent")]),
            .string("c"),
        ])])
        #expect(SlashCommand.list(data: data) == [
            SlashCommand(name: "a", run: .agent), SlashCommand(name: "b", kind: "skill", run: .none),
        ])
        #expect(SlashCommand.list(data: nil).isEmpty && SlashCommand.freshAt(data: data) == nil)
        #expect(SlashCommand.fallback(launched: true).map(\.name) == ["model"])
        #expect(SlashCommand.fallback(launched: false).isEmpty)
        let at = Date(timeIntervalSince1970: 5)
        #expect(try json(Command(.sessionCommand(session: "claude:x", name: "usage"), id: "1", commandID: "c", sentAt: at))
            as NSDictionary == ["t": "cmd", "id": "1", "command_id": "c", "sent_at": 5000, "op": "session.command",
                                "s": "claude:x", "name": "usage"] as NSDictionary)
        let sent = try json(Command(.promptSend(session: "claude:x", text: "/a", command: PromptCommand(name: "a")),
                                    id: "1", commandID: "c", sentAt: at))
        #expect(sent["command"] as? NSDictionary == ["name": "a"] as NSDictionary)
        #expect(Command.Op.commandsList(session: "claude:x").channelOnly)
        #expect(Command.Op.sessionCommand(session: "claude:x", name: "usage").channelOnly)
        #expect(Command.channelOnlyOps.isSuperset(of: ["commands.list", "session.command", "session.close"]))
        #expect(Command.Op.taskStop(session: "claude:x").channelOnly && Command.Op.scheduleCancel(session: "s", task: "t").channelOnly)
        #expect(Command.channelOnlyOps.isSuperset(of: ["tasks.list", "task.output", "task.stop", "schedule.cancel"]))
        #expect(Command.Op.sessionClose(session: "s").channelOnly)
        #expect(!Command.Op.promptSend(session: "claude:x", text: "/a", command: PromptCommand(name: "a")).channelOnly)
    }

    @Test func launchCommands() throws {
        let at = Date(timeIntervalSince1970: 5)
        #expect(try json(Command(.launchCandidates(agent: .codex), id: "1", commandID: "c", sentAt: at)) as NSDictionary == [
            "t": "cmd", "id": "1", "command_id": "c", "sent_at": 5000, "op": "launch.candidates", "agent": "codex",
        ] as NSDictionary)
        let page = try json(Command(.launchCandidates(agent: .claude, query: "rc", cursor: "50")))
        #expect(page["query"] as? String == "rc" && page["cursor"] as? String == "50")
        #expect(try json(Command(.launchStart(agent: .claude, path: "/w/r"), id: "2", commandID: "d", sentAt: at)) as NSDictionary == [
            "t": "cmd", "id": "2", "command_id": "d", "sent_at": 5000, "op": "launch.start", "agent": "claude", "path": "/w/r",
        ] as NSDictionary)
        let start = try json(Command(.launchStart(agent: .codex, path: "/w/r", worktree: true, prompt: "go")))
        #expect(start["worktree"] as? Bool == true && start["prompt"] as? String == "go")
        let end = try json(Command(.sessionEnd(.launch("k3"))))
        #expect(end["op"] as? String == "session.end" && end["launch"] as? String == "k3" && end["s"] == nil)
        #expect(try json(Command(.sessionEnd(.session("claude:n"))))["s"] as? String == "claude:n")
        #expect(Command.Op.launchStart(agent: .claude, path: "/").channelOnly)
        #expect(Command.Op.launchSettings(session: "claude:n", settings: LaunchSettings()).channelOnly)
        #expect(Command.channelOnlyOps.contains("launch.settings"))
        // All defaults: nothing but the session.
        let defaults = try json(Command(.launchSettings(session: "claude:n", settings: LaunchSettings())))
        #expect(defaults["op"] as? String == "launch.settings" && defaults["s"] as? String == "claude:n")
        #expect(defaults["model"] == nil && defaults["effort"] == nil && defaults["mode"] == nil)
        #expect(Command.Op.launchCandidates(agent: .claude).channelOnly && Command.Op.sessionEnd(.launch("k")).channelOnly)
        #expect(!Command.Op.turnStop(session: "s").channelOnly)
        // Never in the outbox: it goes only on a channel.
        #expect(throws: OutboxEntry.ChannelOnly.self) {
            try OutboxEntry(command: Command(.sessionEnd(.session("claude:n"))), host: "h", session: "claude:n", summary: "End")
        }
    }

    @Test func events() throws {
        func event(_ fields: String) throws -> Event {
            guard case .event(let e) = try decode(#"{"t":"event","s":"claude:a","seq":3,"at":10,"# + fields + "}") else {
                throw DenreiError.malformed("not an event")
            }
            return e
        }
        guard case .messageAssistant(true, "done", []) = try event(#""kind":"message.assistant","final":true,"markdown":"done""#).body
        else { Issue.record("message.assistant"); return }
        guard case .sessionUpdated(let s) = try event(#""kind":"session.updated","id":"claude:a","agent":"codex","turn":"new_state""#).body,
              s.agent == .codex, s.turn.rawValue == "new_state"
        else { Issue.record("session.updated"); return }
        guard case .approvalRequested(let a) = try event(#"""
            "kind":"approval.requested","n":4,"tool":"Bash","summary":"ls","input":{"command":"ls","n":[1,null]},
            "command":"ls","cwd":"/Users/u/work","options":["allow","deny","maybe"],"wait_until":99,"displayable":true,"digest":"d1"
            """#).body
        else { Issue.record("approval.requested"); return }
        #expect(a.n == 4 && a.options == [.allow, .deny, "maybe"] && a.command == "ls" && a.displayable)
        #expect(a.cwd == "/Users/u/work")
        #expect(!a.runsOutside("/Users/u/work") && !a.runsOutside("/Users/u/work/") && !a.runsOutside("/Users/u"))
        #expect(!a.runsOutside(nil) && !a.runsOutside(""))
        #expect(a.runsOutside("/Users/u/work/app") && a.runsOutside("/Users/u/wor") && a.runsOutside("/Users/u/other"))
        var b = a
        b.cwd = "/Users/u/work/../other"
        #expect(b.runsOutside("/Users/u/work"))
        #expect(a.digest == "d1")
        #expect(a.input == .object(["command": .string("ls"), "n": .array([.integer(1), .null])]))
        guard case .promptState("c1", .queued, nil, 2) = try event(#""kind":"prompt.state","command_id":"c1","state":"queued","position":2"#).body
        else { Issue.record("prompt.state"); return }
        guard case .promptState("c2", .sent, nil, nil) = try event(#""kind":"prompt.state","command_id":"c2","state":"sent""#).body
        else { Issue.record("prompt.state sent"); return }
        guard case .turnUpdated(.running, 5, .device) = try event(#""kind":"turn.updated","state":"running","gen":5,"origin":"device""#).body
        else { Issue.record("turn.updated"); return }

        // Unknown kinds, and known kinds without their required fields, are kept as unknown.
        let future = try event(#""kind":"future.kind","x":1"#)
        #expect(future.kind == "future.kind")
        guard case .unknown = future.body else { Issue.record("future.kind"); return }
        guard case .unknown = try event(#""kind":"message.user","origin":"pc""#).body else {
            Issue.record("message.user without text"); return
        }
        // Optional fields of an unexpected type read as absent.
        guard case .toolFinished(nil, true, nil, nil) = try event(#""kind":"tool.finished","ok":true,"excerpt":5"#).body
        else { Issue.record("tool.finished"); return }
    }

    @Test func jsonValuesKeepIntegersExact() throws {
        let text = #"{"big":9007199254740993,"neg":-9223372036854775808,"frac":1.5,"huge":1e300,"t":true}"#
        let v = try JSONDecoder().decode(JSONValue.self, from: Data(text.utf8))
        #expect(v == .object([
            "big": .integer(9_007_199_254_740_993), "neg": .integer(.min), "frac": .number(1.5),
            "huge": .number(1e300), "t": .bool(true),
        ]))
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let back = String(decoding: try encoder.encode(v), as: UTF8.self)
        #expect(back.contains(#""big":9007199254740993"#) && back.contains(#""neg":-9223372036854775808"#))
        #expect(back.contains(#""frac":1.5"#))
    }

    @Test func resultsAndUnknownTypes() throws {
        guard case .result(let r) = try decode(#"{"t":"result","id":"1","command_id":"c","ok":false,"code":"no_session","message":"unknown session"}"#)
        else { Issue.record("result"); return }
        #expect(r.id == "1" && r.commandID == "c" && !r.ok && r.code == "no_session" && r.data == nil)
        guard case .unknown(type: "rtc.offer") = try decode(#"{"t":"rtc.offer","sdp":""}"#) else {
            Issue.record("unknown"); return
        }
        #expect(throws: (any Error).self) { try decode(#"{"t":"event","s":"x"}"#) }
    }

    /// What a newer Mac adds without a new revision: fields, and result codes, which read
    /// as they came (docs/spec/05-protocol.md#versions-and-compatibility).
    @Test func aNewerMacsAdditionsAreRead() throws {
        guard case .welcome(let w) = try decode(
            #"{"t":"welcome","host":{"name":"mac","version":"9.0.0","new":{"x":1}},"clock":1,"sessions":[],"new":[1],"rev":1}"#)
        else { Issue.record("welcome"); return }
        #expect(w.host.name == "mac" && w.revisions.read == (1, 1))
        guard case .result(let r) = try decode(
            #"{"t":"result","command_id":"c","ok":false,"code":"brand_new","message":"something new","detail":{"code":"brand_new"},"new":true}"#)
        else { Issue.record("result"); return }
        #expect(r.code == "brand_new" && r.message?.userText == "something new")
        // A revision that isn't one makes the message malformed, as it does for the daemon.
        for bad in [#""rev":-1"#, #""rev":"2""#, #""min_rev":4294967296"#] {
            #expect(throws: (any Error).self) {
                try decode(#"{"t":"welcome","host":{"name":"mac","version":"9.0.0"},"clock":1,"sessions":[],"# + bad + "}")
            }
        }
    }

    @Test func storedIdentitiesRoundTrip() throws {
        let keys = SoftwareDeviceKeys()
        let back = try JSONDecoder().decode(SoftwareDeviceKeys.self, from: JSONEncoder().encode(keys))
        #expect(back.signing.rawRepresentation == keys.signing.rawRepresentation)
        #expect(back.box.rawRepresentation == keys.box.rawRepresentation)
        let hostKey = P256.Signing.PrivateKey().publicKey
        let host = PairedHost(
            key: hostKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
            discoveryKey: DiscoveryKey(key: Data(repeating: 9, count: 32), epoch: 4), lastAddress: "[fe80::1%en0]:7400", enrollment: 1_765_600_000_000)
        let data = try JSONEncoder().encode(host)
        let h = try JSONDecoder().decode(PairedHost.self, from: data)
        #expect(h.id == host.id && h.id == KeyID(publicKey: hostKey))
        #expect(h.key.sec1 == hostKey.sec1 && h.name == "mac" && h.discoveryKey == host.discoveryKey)
        #expect(h.discoveryEpoch == 4)
        #expect(h.lastAddress == "[fe80::1%en0]:7400")
        #expect(h.discoveryTags == LocalTags.discovery(key: Data(repeating: 9, count: 32)))
        let object = try JSONSerialization.jsonObject(with: data) as! [String: Any]
        var wrong = object
        wrong["id"] = KeyID(publicKey: P256.Signing.PrivateKey().publicKey).text
        var short = object
        short["discovery_key"] = Base64URL.encode(Data(count: 31))
        for bad in [wrong, short] {
            #expect(throws: (any Error).self) {
                try JSONDecoder().decode(PairedHost.self, from: JSONSerialization.data(withJSONObject: bad))
            }
        }
        // A host stored without a discovery key still loads (it can only be reached at an
        // address), and fields this version doesn't know are ignored.
        var bare = object
        bare["discovery_key"] = nil
        bare["unknown"] = 1
        let reloaded = try JSONDecoder().decode(PairedHost.self, from: JSONSerialization.data(withJSONObject: bare))
        #expect(reloaded.discoveryKey == nil && reloaded.discoveryTags.isEmpty)
    }
}


/// A connection in memory: the test plays the daemon.
final class MemoryTransport: FrameTransport {
    /// Frames for the device.
    let toDevice = Inbox<Data>()
    /// Frames the device sent.
    let fromDevice = Inbox<Data>()

    /// Refuses writes, as a full send queue does.
    let rejecting = Mutex(false)
    /// `flush` waits until the connection ends, as with a peer that stopped reading.
    let stalling = Mutex(false)
    /// `flush` waits while set, then succeeds, even if the connection ended meanwhile (the
    /// last write was done just before).
    let flushingLate = Mutex(false)
    /// A bounded send queue, as the real transports have: frames wait in it until `wrote`.
    let outbox: WriteQueue?
    private let waiting = Mutex<[Int]>([])
    /// Calls to `flush` so far.
    let flushes = Mutex(0)

    init(queue: (count: Int, bytes: Int)? = nil) {
        outbox = queue.map { WriteQueue(maxCount: $0.count, maxBytes: $0.bytes) }
    }

    /// The network took the oldest `count` frames that wait in the queue (or all of them).
    func wrote(_ count: Int = .max) {
        let done = waiting.withLock { w in
            let done = Array(w.prefix(count))
            w.removeFirst(done.count)
            return done
        }
        for bytes in done { outbox?.written(bytes: bytes) }
    }

    /// Frames waiting in the queue.
    var queued: Int { waiting.withLock { $0.count } }
    var hasRoom: Bool { outbox?.hasRoom ?? true }
    func waitForRoom() async { await outbox?.waitForRoom() }

    func send(_ payload: Data) throws(ConnectionError) {
        if let end = toDevice.ended { throw end }
        if let outbox {
            guard outbox.enqueue(bytes: payload.count, deliver: { waiting.withLock { $0.append(payload.count) } }) else {
                close(.network("full"))
                throw .network("full")
            }
        }
        if rejecting.withLock({ $0 }) {
            close(.network("full"))
            throw .network("full")
        }
        fromDevice.append(payload)
    }
    func flush() async throws(ConnectionError) {
        flushes.withLock { $0 += 1 }
        if flushingLate.withLock({ $0 }) {
            while flushingLate.withLock({ $0 }), !Task.isCancelled { try? await Task.sleep(for: .milliseconds(1)) }
            return
        }
        while stalling.withLock({ $0 }), toDevice.ended == nil {
            try? await Task.sleep(for: .milliseconds(5))
        }
        if let end = toDevice.ended { throw end }
        try await outbox?.flush()
    }
    func receive() async throws(ConnectionError) -> Data {
        do {
            return try await toDevice.next()
        } catch {
            if Task.isCancelled { close(.closed) }
            throw error
        }
    }
    func close(_ reason: ConnectionError) {
        toDevice.finish(reason)
        fromDevice.finish(reason)
        outbox?.finish(reason)
    }

    func push(_ payload: Data) { toDevice.append(payload) }
    func next() async throws -> Data { try await fromDevice.next() }
}

@Suite(.timeLimit(.minutes(1))) struct SessionTests {
    let hostSigner = P256.Signing.PrivateKey()
    let device = SoftwareDeviceKeys()

    var host: PairedHost {
        PairedHost(
            key: hostSigner.publicKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
            discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1_765_600_000_000)
    }

    /// The daemon's side of the handshake, answering the device on `t`.
    func answerHandshake(_ t: MemoryTransport, check: HostCheck) async throws -> Channel {
        let h = try HostHandshake.respond(hostKey: hostSigner, m1: try await t.next())
        t.push(h.m2)
        return try h.finish(m3: try await t.next(), check: check)
    }

    func open(
        ack: AckState = AckState(), timers: ChannelTimers = ChannelTimers()
    ) async throws -> (ChannelSession, Channel, MemoryTransport) {
        let t = MemoryTransport()
        async let session = ChannelSession.open(
            over: t, mode: .device, hostKey: hostSigner.publicKey, deviceID: device.deviceKeys.id,
            auth: .key(device.signing), ack: ack, timers: timers)
        let host = try await answerHandshake(t, check: .key(device.signing.publicKey))
        return (try await session, host, t)
    }

    @Test func messagesFlowAndAreAcknowledgedAfter32() async throws {
        let (session, host, t) = try await open(ack: AckState(delay: .seconds(60)))
        try await session.send(Hello(app: .init(version: "test")))
        let hello = try #require(try host.open(try await t.next()))
        #expect(String(decoding: hello, as: UTF8.self).contains(#""t":"hello""#))

        var messages = session.messages.makeAsyncIterator()
        for i in 0..<32 {
            t.push(try host.seal(Data(#"{"t":"note","i":\#(i)}"#.utf8)))
            #expect(try await messages.next() == Data(#"{"t":"note","i":\#(i)}"#.utf8))
        }
        // The 32nd record is acknowledged at once, with an ack-only record.
        #expect(try host.open(try await t.next()) == Data())
        #expect(host.peerAck == 32)
        #expect(host.recvNext == 2)
        await session.close()
        #expect(try await messages.next() == nil, "a local close ends the stream without an error")
    }

    @Test func acknowledgesAfterTheDelay() async throws {
        let (session, host, t) = try await open(ack: AckState(delay: .milliseconds(50)))
        let start = ContinuousClock.now
        t.push(try host.seal(Data(#"{"t":"note"}"#.utf8)))
        #expect(try host.open(try await t.next()) == Data())
        #expect(ContinuousClock.now - start >= .milliseconds(50))
        #expect(host.peerAck == 1)
        await session.close()
    }

    @Test func aSentMessageCarriesTheAck() async throws {
        let (session, host, t) = try await open(ack: AckState(delay: .milliseconds(50)))
        var messages = session.messages.makeAsyncIterator()
        t.push(try host.seal(Data(#"{"t":"note"}"#.utf8)))
        _ = try await messages.next()
        try await session.send(json: Data("{}".utf8))
        let record = try await t.next()
        #expect(try host.open(record) == Data("{}".utf8))
        try await Task.sleep(for: .milliseconds(200))
        t.close(.closed)
        await #expect(throws: ConnectionError.closed) { try await t.next() }
    }

    @Test func sendsAKeepaliveWhenQuiet() async throws {
        let timers = ChannelTimers(keepalive: .milliseconds(100), silence: .seconds(30))
        // Each instant is read before what the keepalive counts from (the handshake's last
        // send, then the message's), so the bounds hold however slowly the test runs.
        let start = ContinuousClock.now
        let (session, host, t) = try await open(timers: timers)
        #expect(try host.open(try await t.next()) == Data(), "an empty record")
        #expect(ContinuousClock.now - start >= .milliseconds(90))
        // A message sent meanwhile puts the next keepalive off.
        let sent = ContinuousClock.now
        try await session.send(json: Data("{}".utf8))
        #expect(try host.open(try await t.next()) == Data("{}".utf8))
        #expect(try host.open(try await t.next()) == Data())
        #expect(ContinuousClock.now - sent >= .milliseconds(90))
        await session.close()
    }

    @Test func endsASilentConnection() async throws {
        let timers = ChannelTimers(keepalive: .seconds(30), silence: .milliseconds(300))
        let (session, host, t) = try await open(timers: timers)
        // Hearing anything, an empty record included, restarts the clock.
        try await Task.sleep(for: .milliseconds(200))
        t.push(try host.seal(Data()))
        try await Task.sleep(for: .milliseconds(200))
        #expect(await session.closeReason == nil)
        var messages = session.messages.makeAsyncIterator()
        do throws(ConnectionError) {
            _ = try await messages.next()
            Issue.record("expected a timeout")
        } catch {
            guard case .timeout = error else { Issue.record("\(error)"); return }
        }
        #expect(t.toDevice.ended != nil)
    }

    @Test func endsWithTheReason() async throws {
        let (session, _, t) = try await open()
        t.close(.disconnected)
        await #expect(throws: ConnectionError.disconnected) { for try await _ in session.messages {} }
        await #expect(throws: ConnectionError.disconnected) { try await session.send(json: Data("{}".utf8)) }

        // The channel is kept without a transport.
        #expect(await session.closeReason == nil)
        #expect(await session.kept)

        let (session2, host2, t2) = try await open()
        t2.push(try host2.seal(Data(#"{"t":"note"}"#.utf8)))
        var messages2 = session2.messages.makeAsyncIterator()
        try await Task.sleep(for: .milliseconds(100))  // taken off the transport
        await session2.end(.channel(.outOfOrder))
        #expect(try await messages2.next() == Data(#"{"t":"note"}"#.utf8), "what was received comes first")
        do throws(ConnectionError) {
            _ = try await messages2.next()
            Issue.record("expected an error")
        } catch {
            #expect(error == .channel(.outOfOrder))
        }
        #expect(try await messages2.next() == nil, "an ended iterator returns nil")
    }

    @Test func theHandshakeHasADeadline() async throws {
        let t = MemoryTransport()
        await #expect(throws: ConnectionError.timeout("the daemon's handshake")) {
            try await ChannelSession.open(
                over: t, mode: .device, hostKey: hostSigner.publicKey, deviceID: device.deviceKeys.id,
                auth: .key(device.signing), timers: ChannelTimers(handshake: .milliseconds(50)))
        }
        #expect(t.toDevice.ended != nil)
    }

    @Test func theHandshakeDeadlineCoversWritingM3() async throws {
        let t = MemoryTransport()
        t.stalling.withLock { $0 = true }
        let (hostKey, keys) = (hostSigner.publicKey, device)
        let session = Task { () async throws(ConnectionError) -> ChannelSession in
            try await ChannelSession.open(
                over: t, mode: .device, hostKey: hostKey, deviceID: keys.deviceKeys.id,
                auth: .key(keys.signing), timers: ChannelTimers(handshake: .milliseconds(200)))
        }
        _ = try await answerHandshake(t, check: .key(device.signing.publicKey))
        await #expect(throws: ConnectionError.timeout("the daemon's handshake")) { try await session.value }
    }

    @Test func aConnectionLostBeforeM3IsNoSession() async throws {
        let t = MemoryTransport()
        let (hostKey, keys) = (hostSigner.publicKey, device)
        let session = Task { () async throws(ConnectionError) -> ChannelSession in
            try await ChannelSession.open(
                over: t, mode: .device, hostKey: hostKey, deviceID: keys.deviceKeys.id, auth: .key(keys.signing))
        }
        let h = try HostHandshake.respond(hostKey: hostSigner, m1: try await t.next())
        t.push(h.m2)
        t.close(.disconnected)  // M2 still arrives; M3 can't be written
        await #expect(throws: ConnectionError.disconnected) { try await session.value }
    }

    @Test func aCancelledPairingSendsNoM3() async throws {
        let t = MemoryTransport()
        let link = try pairingLink(Data(repeating: 5, count: 32), boxKey: P256.KeyAgreement.PrivateKey().publicKey)
        let keys = device.deviceKeys
        let progress = Pairing.Progress()
        let pairing = Task { () async throws(ConnectionError) -> Pairing in
            try await Pairing.start(link, keys: keys, name: "phone", model: "test", over: t, progress: progress)
        }
        _ = try await t.next()  // M1
        pairing.cancel()
        await #expect(throws: ConnectionError.closed) { try await pairing.value }
        await #expect(throws: ConnectionError.closed, "nothing after M1") { try await t.next() }
        #expect(!progress.ticketMayBeUsed, "the link can be used again")
    }

    @Test func aRejectedWriteLetsTheTransportGo() async throws {
        let (session, host, t) = try await open()
        t.rejecting.withLock { $0 = true }
        // Sealed, so kept: it goes again after a resumption.
        try await session.send(json: Data("{}".utf8))
        #expect(await session.closeReason == nil)
        #expect(await session.transportLost == .network("full"))
        #expect(await session.kept)
        await #expect(throws: ConnectionError.network("full")) { try await session.send(json: Data("{}".utf8)) }
        #expect(host.recvNext == 0)
    }

    @Test func aPairingChannelEndsWithItsTransport() async throws {
        let t = MemoryTransport()
        async let opening = ChannelSession.open(
            over: t, mode: .pairing, hostKey: hostSigner.publicKey, deviceID: device.deviceKeys.id,
            auth: .ticket(Data(repeating: 7, count: 32)))
        _ = try await answerHandshake(t, check: .ticket(Data(repeating: 7, count: 32)))
        let session = try await opening
        t.close(.disconnected)
        await #expect(throws: ConnectionError.disconnected) { for try await _ in session.messages {} }
        #expect(await session.closeReason == .disconnected)
        #expect(await !session.kept)
    }

    /// The daemon's side of a resumption on `t`: R2 for `host`'s state, then R4 once R3
    /// checks. Returns R3's `next_d`.
    func answerResumption(_ t: MemoryTransport, _ host: Channel) async throws -> UInt64 {
        let r1 = try await t.next()
        #expect(r1.first == Resumption.typeR1)
        let r = try HostResume.respond(host, r1: r1)
        t.push(r.r2)
        let (nextD, r4) = try r.finish(host, r3: try await t.next())
        t.push(r4)
        return nextD
    }

    @Test func theChannelMovesToANewTransport() async throws {
        let (session, host, t) = try await open(ack: AckState(delay: .seconds(60)))
        try await session.send(json: Data(#"{"n":1}"#.utf8))
        try await session.send(json: Data(#"{"n":2}"#.utf8))
        #expect(try host.open(try await t.next()) == Data(#"{"n":1}"#.utf8))
        let lost = try await t.next()  // written, but never reaches the daemon
        t.push(try host.seal(Data(#"{"t":"note","e":1}"#.utf8)))
        var messages = session.messages.makeAsyncIterator()
        #expect(try await messages.next() == Data(#"{"t":"note","e":1}"#.utf8))
        t.close(.disconnected)
        await #expect(throws: ConnectionError.disconnected) { _ = try await messages.next() }
        #expect(await session.kept)
        await #expect(throws: ConnectionError.disconnected, "nothing is sealed without a transport") {
            try await session.send(json: Data("{}".utf8))
        }

        let t2 = MemoryTransport()
        let resumed = Task { try await session.resume(over: t2) }
        #expect(try await answerResumption(t2, host) == 1, "R3 acknowledges the message received")
        #expect(try await resumed.value == .resumed)
        // What the daemon missed comes again, byte for byte, before anything new.
        #expect(try await t2.next() == lost)
        #expect(try host.open(lost) == Data(#"{"n":2}"#.utf8))
        try await session.send(json: Data(#"{"n":3}"#.utf8))
        #expect(try host.open(try await t2.next()) == Data(#"{"n":3}"#.utf8))
        t2.push(try host.seal(Data(#"{"t":"note","e":2}"#.utf8)))
        var again = session.messages.makeAsyncIterator()
        #expect(try await again.next() == Data(#"{"t":"note","e":2}"#.utf8))
        #expect(await session.closeReason == nil)
        #expect(await session.transportLost == nil)
        #expect(t.toDevice.ended != nil)
        await session.close()
    }

    @Test func aSwitchLetsTheOldTransportGo() async throws {
        let (session, host, t) = try await open()
        let t2 = MemoryTransport()
        let resumed = Task { try await session.resume(over: t2) }
        _ = try await answerResumption(t2, host)
        #expect(try await resumed.value == .resumed)
        #expect(t.toDevice.ended == .closed)
        // A record arriving late on the old transport isn't read.
        try await session.send(json: Data("{}".utf8))
        #expect(try host.open(try await t2.next()) == Data("{}".utf8))
        await session.close()
    }

    @Test func aRefusedResumptionEndsTheChannelAndLeavesTheTransport() async throws {
        let (session, _, t) = try await open()
        t.close(.disconnected)
        await #expect(throws: ConnectionError.disconnected) { for try await _ in session.messages {} }
        let t2 = MemoryTransport()
        let resumed = Task { try await session.resume(over: t2) }
        _ = try await t2.next()
        t2.push(Handshake.abort(reason: "unknown channel"))
        #expect(try await resumed.value == .refused("unknown channel"))
        #expect(await session.closeReason == .channel(.aborted("unknown channel")))
        #expect(t2.toDevice.ended == nil, "open for M1")
    }

    @Test func aRefusedResumptionFallsBackToTheHandshake() async throws {
        let (session, _, t) = try await open()
        t.close(.disconnected)
        await #expect(throws: ConnectionError.disconnected) { for try await _ in session.messages {} }
        let kept = try #require(await ChannelSession.Kept(session))
        let t2 = MemoryTransport()
        let (host, keys) = (host, device.deviceKeys)
        let established = Task {
            try await ChannelSession.establish(to: host, keys: keys, over: t2, path: .local, kept: kept)
        }
        #expect(try await t2.next().first == Resumption.typeR1)
        t2.push(Handshake.abort(reason: "unknown channel"))
        _ = try await answerHandshake(t2, check: .key(device.signing.publicKey))
        guard case .opened(let opened) = try await established.value else {
            Issue.record("expected a new channel")
            return
        }
        #expect(opened.session !== session)
        #expect(await session.closeReason == .channel(.aborted("unknown channel")))
        await opened.session.close()
    }

    @Test func anAbortAnsweringR3KeepsTheChannelAndIsNoRefusal() async throws {
        let (session, host, t) = try await open()
        t.close(.disconnected)
        let t2 = MemoryTransport()
        let first = Task { try await session.resume(over: t2) }
        t2.push(try HostResume.respond(host, r1: try await t2.next()).r2)
        _ = try await t2.next()  // R3
        t2.push(Handshake.abort(reason: "try again"))
        do {
            _ = try await first.value
            Issue.record("expected an error")
        } catch let error as ConnectionError {
            #expect(error.refusal == nil, "the device isn't refused: its channel goes on")
            #expect(error.description.contains("try again"))
        }
        #expect(t2.toDevice.ended != nil)
        #expect(await session.kept)

        let t3 = MemoryTransport()
        let second = Task { try await session.resume(over: t3) }
        _ = try await answerResumption(t3, host)
        #expect(try await second.value == .resumed)
        await session.close()
    }

    /// A session whose resumption over the returned transport has sent R3 and waits for R4.
    func switching() async throws -> (ChannelSession, Channel, MemoryTransport, r4: Data, Task<ChannelSession.ResumeOutcome, any Error>) {
        let (session, host, _) = try await open()
        let t2 = MemoryTransport()
        let resumed = Task { try await session.resume(over: t2) }
        let r = try HostResume.respond(host, r1: try await t2.next())
        t2.push(r.r2)
        let (_, r4) = try r.finish(host, r3: try await t2.next())
        return (session, host, t2, r4, resumed)
    }

    @Test func aFlushWaitsForTheSwitchToEnd() async throws {
        let (session, host, t2, r4, resumed) = try await switching()
        let flushed = Mutex(false)
        let flush = Task {
            try await session.flush()
            flushed.withLock { $0 = true }
        }
        while await session.waitingForWakeup == 0 { try await Task.sleep(for: .milliseconds(1)) }
        #expect(!flushed.withLock { $0 })
        t2.push(r4)
        try await flush.value
        #expect(try await resumed.value == .resumed)
        try await session.send(json: Data("{}".utf8))
        #expect(try host.open(try await t2.next()) == Data("{}".utf8))
        await session.close()
    }

    @Test func aFlushEndsWithAFailedSwitchOrWithTheChannel() async throws {
        do {
            let (session, _, t2, _, resumed) = try await switching()
            let flush = Task { try await session.flush() }
            while await session.waitingForWakeup == 0 { try await Task.sleep(for: .milliseconds(1)) }
            t2.close(.disconnected)  // no R4
            await #expect(throws: ConnectionError.disconnected) { try await flush.value }
            await #expect(throws: ConnectionError.disconnected) { try await resumed.value }
            #expect(await session.kept)
            await #expect(throws: ConnectionError.disconnected, "nor does it wait without a resumption") {
                try await session.flush()
            }
            await session.close()
        }
        do {
            let (session, _, _, _, resumed) = try await switching()
            let flush = Task { try await session.flush() }
            while await session.waitingForWakeup == 0 { try await Task.sleep(for: .milliseconds(1)) }
            await session.close()
            await #expect(throws: ConnectionError.closed) { try await flush.value }
            await #expect(throws: ConnectionError.closed) { try await resumed.value }
        }
        do {
            let (session, _, _, _, resumed) = try await switching()
            let flush = Task { try await session.flush() }
            while await session.waitingForWakeup == 0 { try await Task.sleep(for: .milliseconds(1)) }
            flush.cancel()
            await #expect(throws: ConnectionError.closed) { try await flush.value }
            #expect(await session.closeReason == nil)
            await session.close()
            _ = try? await resumed.value
        }
    }

    @Test func aFlushUnderWayFollowsTheChannelToItsNewTransport() async throws {
        let (session, host, t) = try await open()
        t.stalling.withLock { $0 = true }
        try await session.send(json: Data(#"{"n":1}"#.utf8))
        let before = t.flushes.withLock { $0 }
        let flushed = Mutex(false)
        let flush = Task {
            try await session.flush()
            flushed.withLock { $0 = true }
        }
        while t.flushes.withLock({ $0 }) == before { try await Task.sleep(for: .milliseconds(1)) }
        let t2 = MemoryTransport(queue: TCPTransport.sendQueue)
        let resumed = Task { try await session.resume(over: t2) }
        _ = try await answerResumption(t2, host)
        #expect(try await resumed.value == .resumed)
        #expect(try host.open(try await t2.next()) == Data(#"{"n":1}"#.utf8))
        try await Task.sleep(for: .milliseconds(50))
        #expect(!flushed.withLock { $0 }, "sent again, and not written yet")
        t2.wrote()
        try await flush.value
        await session.close()
    }

    /// The old transport's flush succeeds only after the switch: that isn't enough.
    @Test(arguments: [true, false]) func aFlushThatSucceedsOnTheOldTransportGoesOn(answered: Bool) async throws {
        let (session, host, t) = try await open()
        t.flushingLate.withLock { $0 = true }
        try await session.send(json: Data(#"{"n":1}"#.utf8))
        let before = t.flushes.withLock { $0 }
        let flushed = Mutex(false)
        let flush = Task {
            try await session.flush()
            flushed.withLock { $0 = true }
        }
        while t.flushes.withLock({ $0 }) == before { try await Task.sleep(for: .milliseconds(1)) }
        let t2 = MemoryTransport(queue: TCPTransport.sendQueue)
        let resumed = Task { try await session.resume(over: t2) }
        let r = try HostResume.respond(host, r1: try await t2.next())
        t2.push(r.r2)
        let (_, r4) = try r.finish(host, r3: try await t2.next())
        guard answered else {
            t2.close(.disconnected)
            await #expect(throws: ConnectionError.disconnected) { try await resumed.value }
            t.flushingLate.withLock { $0 = false }
            await #expect(throws: ConnectionError.disconnected) { try await flush.value }
            await session.close()
            return
        }
        t.flushingLate.withLock { $0 = false }
        try await Task.sleep(for: .milliseconds(50))
        #expect(!flushed.withLock { $0 })
        t2.push(r4)
        #expect(try await resumed.value == .resumed)
        #expect(try host.open(try await t2.next()) == Data(#"{"n":1}"#.utf8))
        #expect(!flushed.withLock { $0 })
        t2.wrote()
        try await flush.value
        await session.close()
    }

    /// The bounds of both paths' send queues.
    @Test(arguments: [TCPTransport.sendQueue.count, RtcAttempt.sendQueue.count])
    func manySmallRecordsWaitForASlowTransport(limit: Int) async throws {
        let (session, host, t) = try await open(ack: AckState(delay: .seconds(60)))
        t.close(.disconnected)
        let t2 = MemoryTransport(queue: (limit, 8 * 1024 * 1024))
        let resumed = Task { try await session.resume(over: t2) }
        _ = try await answerResumption(t2, host)
        #expect(try await resumed.value == .resumed)
        t2.wrote()
        // Far from filling the window, but more than the queue takes while nothing is written.
        let count = limit + 200
        let sending = Task {
            for i in 0..<count { try await session.send(json: Data(#"{"n":\#(i)}"#.utf8)) }
        }
        try await Task.sleep(for: .milliseconds(200))
        // Nor do acknowledgements, for what the daemon sends meanwhile, fill it.
        for i in 0..<(limit * 32) { t2.push(try host.seal(Data(#"{"t":"note","i":\#(i)}"#.utf8))) }
        var messages = session.messages.makeAsyncIterator()
        for _ in 0..<(limit * 32) { _ = try await messages.next() }
        #expect(await !session.kept, "the transport is not given up")
        let writing = Task {
            while !Task.isCancelled {
                t2.wrote(10)
                try? await Task.sleep(for: .milliseconds(1))
            }
        }
        defer { writing.cancel() }
        try await sending.value
        var received = 0
        while received < count {
            guard let json = try host.open(try await t2.next()) else { continue }
            if json.isEmpty { continue }
            #expect(json == Data(#"{"n":\#(received)}"#.utf8))
            received += 1
        }
        await session.close()
    }

    /// A session on a transport whose queue takes 8 frames, half of it full.
    func halfFull(
        timers: ChannelTimers = ChannelTimers()
    ) async throws -> (ChannelSession, Channel, MemoryTransport) {
        let (session, host, _) = try await open(ack: AckState(delay: .milliseconds(1)), timers: timers)
        let t = MemoryTransport(queue: (8, 8 * 1024 * 1024))
        let resumed = Task { try await session.resume(over: t) }
        _ = try await answerResumption(t, host)
        #expect(try await resumed.value == .resumed)
        t.wrote()
        for _ in 0..<4 { try await session.send(json: Data(#"{"n":0}"#.utf8)) }
        for _ in 0..<4 { _ = try host.open(try await t.next()) }
        return (session, host, t)
    }

    @Test func acknowledgementsDontTakeASendersRoom() async throws {
        let (session, host, t) = try await halfFull()
        let sending = Task { try await session.send(json: Data(#"{"n":1}"#.utf8)) }
        while await session.waitingForWakeup == 0 { try await Task.sleep(for: .milliseconds(1)) }
        t.push(try host.seal(Data(#"{"t":"note"}"#.utf8)))
        try await Task.sleep(for: .milliseconds(50))  // the acknowledgement is due
        #expect(t.queued == 4)
        t.wrote(1)
        let next = try host.open(try await t.next())
        #expect(next == Data(#"{"n":1}"#.utf8), "the message goes first, and carries it")
        #expect(host.unackedBytes == 0)
        try await sending.value
        await session.close()
    }

    @Test func aDeferredAcknowledgementGoesOnceThereIsRoom() async throws {
        let (session, host, t) = try await halfFull()
        t.push(try host.seal(Data(#"{"t":"note"}"#.utf8)))
        try await Task.sleep(for: .milliseconds(50))
        #expect(t.queued == 4, "nothing more while half full")
        t.wrote(1)
        #expect(try host.open(try await t.next()) == Data())
        #expect(host.unackedBytes == 0)
        await session.close()
    }

    @Test func aTransportThatTakesNothingIsLetGo() async throws {
        let (session, host, t) = try await halfFull(timers: ChannelTimers(keepalive: .milliseconds(50), silence: .milliseconds(400)))
        // The daemon is heard, but nothing is written.
        let hearing = Task {
            while !Task.isCancelled, t.toDevice.ended == nil {
                t.push(try host.seal(Data()))
                try? await Task.sleep(for: .milliseconds(50))
            }
        }
        defer { hearing.cancel() }
        let sending = Task { try await session.send(json: Data(#"{"n":1}"#.utf8)) }
        await #expect(throws: ConnectionError.self) { try await sending.value }
        #expect(await session.transportLost?.description.contains("to take what was sent") == true)
        #expect(await session.kept, "the channel is kept, to be resumed")
        await session.close()
    }

    @Test(arguments: [TCPTransport.sendQueue.count, RtcAttempt.sendQueue.count])
    func manySmallRecordsAreSentAgain(limit: Int) async throws {
        let (session, host, t) = try await open()
        let count = 3 * limit
        for i in 0..<count { try await session.send(json: Data(#"{"n":\#(i)}"#.utf8)) }
        t.close(.disconnected)
        let t2 = MemoryTransport(queue: (limit, 8 * 1024 * 1024))
        let resumed = Task { try await session.resume(over: t2) }
        let writing = Task {
            while !Task.isCancelled {
                t2.wrote(10)
                try? await Task.sleep(for: .milliseconds(1))
            }
        }
        defer { writing.cancel() }
        #expect(try await answerResumption(t2, host) == 0)
        #expect(try await resumed.value == .resumed)
        // New ones at the same time, after them.
        let sending = Task {
            for i in count..<(2 * count) { try await session.send(json: Data(#"{"n":\#(i)}"#.utf8)) }
        }
        for i in 0..<(2 * count) {
            #expect(try host.open(try await t2.next()) == Data(#"{"n":\#(i)}"#.utf8))
        }
        try await sending.value
        await session.close()
    }

    /// As `open`, over TCP on the loopback interface: the test plays the daemon on the
    /// returned connection.
    func openOverTCP(_ listener: LoopbackListener) async throws -> (ChannelSession, Channel, TCPTransport) {
        let client = try await TCPTransport.connect(to: listener.endpoint)
        let server = try await listener.transport()
        async let session = ChannelSession.open(
            over: client, mode: .device, hostKey: hostSigner.publicKey, deviceID: device.deviceKeys.id,
            auth: .key(device.signing))
        let h = try HostHandshake.respond(hostKey: hostSigner, m1: try await server.receive())
        try server.send(h.m2)
        let host = try h.finish(m3: try await server.receive(), check: .key(device.signing.publicKey))
        return (try await session, host, server)
    }

    @Test func aBurstOfSmallRecordsOverTCPArrives() async throws {
        let listener = try await LoopbackListener()
        let (session, host, server) = try await openOverTCP(listener)
        // The daemon reads nothing for a while: about 6 MB, inside the window, has to wait.
        let count = 40_000
        let pad = String(repeating: "x", count: 100)
        let sending = Task {
            for i in 0..<count { try await session.send(json: Data(#"{"n":\#(i),"pad":"\#(pad)"}"#.utf8)) }
        }
        try await Task.sleep(for: .seconds(1))
        #expect(await !session.kept, "the connection is not given up")
        for i in 0..<count {
            let json = try host.open(try await server.receive())
            guard json == Data(#"{"n":\#(i),"pad":"\#(pad)"}"#.utf8) else {
                Issue.record("record \(i)")
                break
            }
            if i % 32 == 31 { try server.send(try host.seal(Data())) }
        }
        try await sending.value
        await session.close()
    }

    @Test func noR4KeepsTheChannelForAnotherTry() async throws {
        let (session, host, t) = try await open(timers: ChannelTimers(handshake: .milliseconds(100)))
        t.close(.disconnected)
        let t2 = MemoryTransport()
        let first = Task { try await session.resume(over: t2) }
        let r = try HostResume.respond(host, r1: try await t2.next())
        t2.push(r.r2)
        _ = try await t2.next()  // R3, and no R4
        await #expect(throws: ConnectionError.timeout("the daemon's resumption")) { try await first.value }
        #expect(t2.toDevice.ended != nil)
        #expect(await session.kept)

        let t3 = MemoryTransport()
        let second = Task { try await session.resume(over: t3) }
        _ = try await answerResumption(t3, host)
        #expect(try await second.value == .resumed)
        await session.close()
    }

    @Test func aForgedR2KeepsTheChannel() async throws {
        let (session, host, t) = try await open()
        t.close(.disconnected)
        let t2 = MemoryTransport()
        let resumed = Task { try await session.resume(over: t2) }
        var r2 = try HostResume.respond(host, r1: try await t2.next()).r2
        r2[r2.count - 1] ^= 1
        t2.push(r2)
        await #expect(throws: ConnectionError.channel(.badSignature)) { try await resumed.value }
        #expect(await session.kept)
    }

    @Test func resumptionsRunOneAtATime() async throws {
        let (session, host, t) = try await open()
        t.close(.disconnected)
        let epoch = await session.resumptions
        let (a, b, c) = (MemoryTransport(), MemoryTransport(), MemoryTransport())
        let first = Task { try await session.resume(over: a, epoch: epoch) }
        let r1 = try await a.next()
        let second = Task { try await session.resume(over: b, epoch: epoch) }
        try await Task.sleep(for: .milliseconds(30))  // waiting, before the third
        let third = Task { try await session.resume(over: c, epoch: epoch) }
        let sent = Mutex(0)
        let watch = Task {
            _ = try? await b.next()
            sent.withLock { $0 += 1 }
        }
        try await Task.sleep(for: .milliseconds(100))
        #expect(sent.withLock { $0 } == 0, "no R1 while another resumption is under way")
        // The first fails before R3: only its transport closes, and the next one tries.
        a.push(Data([Resumption.typeR2]))
        await #expect(throws: ConnectionError.channel(.malformed("r2"))) { try await first.value }
        _ = r1
        await watch.value
        #expect(sent.withLock { $0 } == 1)
        // That one is lost (its R1 was taken above), so answer the next on `c` once `b` fails.
        b.close(.disconnected)
        await #expect(throws: ConnectionError.disconnected) { try await second.value }
        _ = try await answerResumption(c, host)
        #expect(try await third.value == .resumed)
        // One started before that resumption sends nothing.
        let d = MemoryTransport()
        await #expect(throws: ConnectionError.closed) { try await session.resume(over: d, epoch: epoch) }
        #expect(d.fromDevice.ended != nil)
        await session.close()
    }

    @Test func aRefusalAnswersTheResumptionsWaiting() async throws {
        let (session, _, t) = try await open()
        t.close(.disconnected)
        let (a, b) = (MemoryTransport(), MemoryTransport())
        let first = Task { try await session.resume(over: a) }
        _ = try await a.next()
        let second = Task { try await session.resume(over: b) }
        try await Task.sleep(for: .milliseconds(50))
        a.push(Handshake.abort(reason: "unknown channel"))
        #expect(try await first.value == .refused("unknown channel"))
        #expect(try await second.value == .refused("unknown channel"))
        #expect(b.toDevice.ended == nil, "open for M1, with nothing sent")
    }

    @Test func aMissingR4LetsTheNextCandidateTry() async throws {
        let (session, host, t) = try await open(timers: ChannelTimers(handshake: .milliseconds(400)))
        t.close(.disconnected)
        let epoch = await session.resumptions
        let (a, b) = (MemoryTransport(), MemoryTransport())
        let first = Task { try await session.resume(over: a, epoch: epoch) }
        let r = try HostResume.respond(host, r1: try await a.next())
        a.push(r.r2)
        _ = try await a.next()  // R3, and no R4
        try await Task.sleep(for: .milliseconds(250))
        let second = Task { try await session.resume(over: b, epoch: epoch) }
        await #expect(throws: ConnectionError.timeout("the daemon's resumption")) { try await first.value }
        _ = try await answerResumption(b, host)
        #expect(try await second.value == .resumed)
        await session.close()
    }

    @Test func recordsAcknowledgedMeanwhileAreNotSentAgain() async throws {
        let (session, host, t) = try await open()
        try await session.send(json: Data(#"{"n":0}"#.utf8))
        try await session.send(json: Data(#"{"n":1}"#.utf8))
        _ = try host.open(try await t.next())
        let t2 = MemoryTransport()
        let resumed = Task { try await session.resume(over: t2) }
        // R2 says 1, but the old transport, still carrying the channel, then delivers and
        // acknowledges record 1.
        let r = try HostResume.respond(host, r1: try await t2.next())
        #expect(try host.open(try await t.next()) == Data(#"{"n":1}"#.utf8))
        t.push(try host.seal(Data()))
        try await Task.sleep(for: .milliseconds(100))
        t2.push(r.r2)
        let (_, r4) = try r.finish(host, r3: try await t2.next())
        t2.push(r4)
        #expect(try await resumed.value == .resumed)
        try await session.send(json: Data(#"{"n":2}"#.utf8))
        #expect(try host.open(try await t2.next()) == Data(#"{"n":2}"#.utf8), "nothing sent again")
        await session.close()
    }

    @Test func aSendGivenUpWhileWaitingSendsNothing() async throws {
        let (session, host, t) = try await open()
        let big = Data(repeating: UInt8(ascii: "a"), count: Channel.maxPlaintext)
        for _ in 0..<31 { try await session.send(json: big) }
        let waiting = Task { try await session.send(json: big) }
        try await Task.sleep(for: .milliseconds(50))
        waiting.cancel()
        await #expect(throws: ConnectionError.closed) { try await waiting.value }
        for _ in 0..<31 { _ = try host.open(try await t.next()) }
        t.push(try host.seal(Data()))
        try await Task.sleep(for: .milliseconds(50))
        try await session.send(json: Data("{}".utf8))
        #expect(try host.open(try await t.next()) == Data("{}".utf8))
        await session.close()
    }

    @Test func aClaimIsAskedOnlyOnceTheMessageCanGo() async throws {
        let (session, host, t) = try await open()
        let big = Data(repeating: UInt8(ascii: "a"), count: Channel.maxPlaintext)
        for _ in 0..<31 { try await session.send(json: big) }
        let asked = Mutex(0)
        let waiting = Task {
            try await session.send(json: big, if: {
                asked.withLock { $0 += 1 }
                return false
            })
        }
        try await Task.sleep(for: .milliseconds(100))
        #expect(asked.withLock { $0 } == 0, "not while the window is full")
        for _ in 0..<31 { _ = try host.open(try await t.next()) }
        t.push(try host.seal(Data()))
        #expect(try await waiting.value == false)
        #expect(asked.withLock { $0 } == 1)
        try await session.send(json: Data("{}".utf8))
        #expect(try host.open(try await t.next()) == Data("{}".utf8), "nothing sealed for the refused claim")
        await session.close()
    }

    @Test func aClaimedMessageGoesAfterAResumption() async throws {
        let (session, host, t) = try await open()
        // The transport goes while the claim is asked: the message is sealed all the same,
        // and goes once the channel has moved.
        let sent = try await session.send(json: Data(#"{"n":1}"#.utf8), if: {
            t.close(.disconnected)
            try? await Task.sleep(for: .milliseconds(50))
            return true
        })
        #expect(sent)
        #expect(await session.kept)
        let t2 = MemoryTransport()
        let resumed = Task { try await session.resume(over: t2) }
        _ = try await answerResumption(t2, host)
        #expect(try await resumed.value == .resumed)
        #expect(try host.open(try await t2.next()) == Data(#"{"n":1}"#.utf8))
        await session.close()
    }

    @Test func endingTheChannelClosesTheResumptionUnderWay() async throws {
        let (session, _, t) = try await open()
        t.close(.disconnected)
        let t2 = MemoryTransport()
        let resumed = Task { try await session.resume(over: t2) }
        _ = try await t2.next()  // R1, and no R2
        await session.close()
        await #expect(throws: ConnectionError.closed) { try await resumed.value }
        #expect(t2.toDevice.ended != nil)
    }

    @Test func aMessageThatIsNotValidEndsTheChannel() async throws {
        let (session, host, t) = try await open()
        t.push(try host.seal(Data(#"{"t":"result"}"#.utf8)))
        await #expect(throws: ConnectionError.unexpected("a message that is not valid")) {
            for try await _ in session.messages {}
        }
        #expect(await !session.kept)
    }

    @Test func aGapOrAForgedRecordClosesOnlyTheTransport() async throws {
        let (session, host, t) = try await open()
        let lost = try host.seal(Data(#"{"t":"note","lost":1}"#.utf8))
        var forged = try host.seal(Data(#"{"t":"note","after":1}"#.utf8))
        let gap = forged
        forged[forged.count - 1] ^= 1
        t.push(forged)
        var messages = session.messages.makeAsyncIterator()
        await #expect(throws: ConnectionError.channel(.crypto)) { _ = try await messages.next() }
        #expect(await session.kept)
        let t2 = MemoryTransport()
        let resumed = Task { try await session.resume(over: t2) }
        _ = try await answerResumption(t2, host)
        #expect(try await resumed.value == .resumed)
        // Authenticated, after a record lost with a transport: this transport goes too.
        t2.push(gap)
        messages = session.messages.makeAsyncIterator()
        await #expect(throws: ConnectionError.channel(.outOfOrder)) { _ = try await messages.next() }
        #expect(await session.kept)
        // The next resumption brings what was missing, in order.
        let t3 = MemoryTransport()
        let again = Task { try await session.resume(over: t3) }
        let nextD = try await answerResumption(t3, host)
        #expect(try await again.value == .resumed)
        #expect(try host.resend(from: nextD) == [lost, gap])
        t3.push(lost)
        t3.push(gap)
        messages = session.messages.makeAsyncIterator()
        #expect(try await messages.next() == Data(#"{"t":"note","lost":1}"#.utf8))
        #expect(try await messages.next() == Data(#"{"t":"note","after":1}"#.utf8))
        await session.close()
    }

    @Test func messagesWaitForRoomInTheWindow() async throws {
        let (session, host, t) = try await open()
        let big = Data(repeating: UInt8(ascii: "a"), count: Channel.maxPlaintext)
        // 31 such records fit 8 MiB; the 32nd waits for an acknowledgement.
        for _ in 0..<31 { try await session.send(json: big) }
        let waiting = Task { try await session.send(json: big) }
        try await Task.sleep(for: .milliseconds(100))
        for _ in 0..<31 { _ = try host.open(try await t.next()) }
        let early = Mutex(false)
        let next = Task {
            let frame = try await t.next()
            early.withLock { $0 = true }
            return frame
        }
        try await Task.sleep(for: .milliseconds(100))
        #expect(!early.withLock { $0 }, "nothing goes beyond the window")
        t.push(try host.seal(Data()))  // acknowledges all 31
        try await waiting.value
        #expect(try host.open(try await next.value) == big)
        await session.close()
    }

    @Test func anAbortedHandshakeSaysWhy() async throws {
        let t = MemoryTransport()
        let keys = device.deviceKeys
        async let session = ChannelSession.connect(to: host, keys: keys, hello: hello, over: t)
        _ = try await t.next()
        t.push(Handshake.abort(reason: "this device is not paired"))
        do {
            _ = try await session
            Issue.record("expected a refusal")
        } catch let error as ConnectionError {
            #expect(error == .channel(.aborted("this device is not paired")))
            #expect(error.refusal == "this device is not paired")
        }
        #expect(t.toDevice.ended != nil)
    }

    @Test func cancellingTheReaderClosesTheSession() async throws {
        let (session, host, t) = try await open()
        let reader = Task { () async throws -> [Data?] in
            var messages = session.messages.makeAsyncIterator()
            let first = try await messages.next()
            return [first, try await messages.next()]
        }
        try await Task.sleep(for: .milliseconds(20))
        reader.cancel()
        #expect(try await reader.value == [nil, nil])
        #expect(await session.closeReason == .closed)
        #expect(t.toDevice.ended == .closed)
        t.push(try host.seal(Data(#"{"t":"note"}"#.utf8)))
        var again = session.messages.makeAsyncIterator()
        #expect(try await again.next() == nil)
    }

    @Test func aStaleAckTimerDoesNothing() async throws {
        let (session, host, t) = try await open(ack: AckState(delay: .seconds(60)))
        var messages = session.messages.makeAsyncIterator()
        t.push(try host.seal(Data(#"{"t":"note"}"#.utf8)))  // starts the timer of batch 0
        _ = try await messages.next()
        try await session.send(json: Data("{}".utf8))  // carries the ack: batch 1 begins
        _ = try host.open(try await t.next())
        t.push(try host.seal(Data(#"{"t":"note"}"#.utf8)))  // starts the timer of batch 1
        _ = try await messages.next()
        // Batch 0's timer waking late must not acknowledge batch 1 early.
        await session.ackTimerFired(0)
        t.close(.closed)
        await #expect(throws: ConnectionError.closed) { try await t.next() }
    }

    @Test func droppingTheSessionClosesIt() async throws {
        let t: MemoryTransport
        do {
            let (session, _, transport) = try await open()
            t = transport
            try await session.send(json: Data("{}".utf8))
        }
        for _ in 0..<100 where t.toDevice.ended == nil {
            try await Task.sleep(for: .milliseconds(10))
        }
        #expect(t.toDevice.ended == .closed)
    }

    @Test func cancellingAConnectClosesTheConnection() async throws {
        let t = MemoryTransport()
        let (host, keys, hello) = (host, device.deviceKeys, hello)
        let connect = Task { () async throws(ConnectionError) -> ChannelSession.Connected in
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, over: t)
        }
        _ = try await t.next()  // M1: now waiting for M2
        connect.cancel()
        await #expect(throws: ConnectionError.closed) { try await connect.value }
        #expect(t.toDevice.ended == .closed)
    }

    let hello = Hello(app: .init(version: "test"))
    static let welcome = Data(#"{"t":"welcome","host":{"name":"mac","version":"1"},"clock":1,"sessions":[]}"#.utf8)

    @Test func connectsAsADeviceUpToWelcome() async throws {
        let t = MemoryTransport()
        let keys = device.deviceKeys
        async let connected = ChannelSession.connect(to: host, keys: keys, hello: hello, over: t)
        let channel = try await answerHandshake(t, check: .key(device.signing.publicKey))
        let hello = try #require(try channel.open(try await t.next()))
        #expect(String(decoding: hello, as: UTF8.self).contains(#""t":"hello""#))
        t.push(try channel.seal(Self.welcome))
        t.push(try channel.seal(Data(#"{"t":"caught_up"}"#.utf8)))
        let c = try await connected
        #expect(c.welcome == Self.welcome && c.address == nil)
        var messages = c.session.messages.makeAsyncIterator()
        guard case .caughtUp = try ServerMessage(json: try #require(try await messages.next())) else {
            Issue.record("expected caught_up after the welcome"); return
        }
        await c.session.close()
    }

    @Test func aCandidateWithoutWelcomeFails() async throws {
        let (host, keys, hello) = (host, device.deviceKeys, hello)
        let t = MemoryTransport()
        let connected = Task { () async throws(ConnectionError) -> ChannelSession.Connected in
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, over: t)
        }
        let channel = try await answerHandshake(t, check: .key(device.signing.publicKey))
        _ = try await t.next()
        t.push(try channel.seal(Data(#"{"t":"caught_up"}"#.utf8)))
        await #expect(throws: ConnectionError.unexpected("expected welcome from the daemon")) { try await connected.value }
        #expect(t.toDevice.ended != nil)

        let silent = MemoryTransport()
        let late = Task { () async throws(ConnectionError) -> ChannelSession.Connected in
            try await ChannelSession.connect(
                to: host, keys: keys, hello: hello, over: silent, timers: ChannelTimers(welcome: .milliseconds(100)))
        }
        _ = try await answerHandshake(silent, check: .key(device.signing.publicKey))
        await #expect(throws: ConnectionError.timeout("the daemon's welcome")) { try await late.value }
    }

    @Test func aHostWithNothingToFindItByIsRefused() async throws {
        var host = host
        host.restore(discoveryKey: nil, epoch: 0)
        await #expect(throws: ConnectionError.self) {
            try await ChannelSession.connect(to: host, keys: device.deviceKeys, hello: hello, browsing: .milliseconds(10))
        }
    }

    @Test func deadlines() async throws {
        let t = MemoryTransport()
        await #expect(throws: ConnectionError.timeout("the daemon")) {
            try await withDeadline(t, .milliseconds(50), "the daemon") { () async throws(ConnectionError) in
                _ = try await t.receive()
            }
        }
        #expect(t.toDevice.ended == .timeout("the daemon"))
    }

    func pairingLink(_ ticket: Data, boxKey: P256.KeyAgreement.PublicKey) throws -> PairingLink {
        try PairingLink(
            "denrei://pair?v=2&host=\(KeyID(publicKey: hostSigner.publicKey).text)"
                + "&hk=\(Base64URL.encode(hostSigner.publicKey.sec1))&bk=\(Base64URL.encode(boxKey.x963Representation))"
                + "&t=\(Base64URL.encode(ticket))")
    }

    enum Answer: CaseIterable {
        case confirmed, refused, badConfirmation, cancelledAtMac, cancelledOnDevice, expired, otherBoxKey, shortDiscoveryKey, numericDiscoveryKey,
             noDiscoveryKey, noEpoch, zeroEpoch, textEpoch
    }

    @Test(arguments: Answer.allCases) func pairs(answer: Answer) async throws {
        let ticket = Data(repeating: 5, count: 32)
        let boxKey = P256.KeyAgreement.PrivateKey().publicKey
        let discoveryKey = Data(repeating: 6, count: 32)
        let link = try pairingLink(ticket, boxKey: boxKey)
        let t = MemoryTransport()
        let keys = device.deviceKeys
        let progress = Pairing.Progress()
        async let started = Pairing.start(link, keys: keys, name: "phone", model: "test", over: t, progress: progress)
        let channel = try await answerHandshake(t, check: .ticket(ticket))

        let request = try #require(try channel.open(try await t.next()))
        let all = try #require(try JSONSerialization.jsonObject(with: request) as? [String: Any])
        // With the revisions the app speaks.
        #expect(all["rev"] as? Int == 1 && all["min_rev"] as? Int == 1)
        let fields = all.compactMapValues { $0 as? String }
        #expect(fields["t"] == "pair" && fields["name"] == "phone" && fields["model"] == "test")
        // Only what pairing needs.
        #expect(Set(all.keys) == ["t", "name", "model", "sign_key", "box_key", "proof", "rev", "min_rev"])
        let signKey = try P256.Signing.PublicKey(sec1: Base64URL.decode(try #require(fields["sign_key"])))
        try PairingProof.verify(
            Base64URL.decode(try #require(fields["proof"])), deviceID: keys.id, deviceKey: signKey, th3: channel.th3)
        #expect(try Base64URL.decode(try #require(fields["box_key"])) == keys.boxKey.x963Representation)
        // The Mac shows the words now, under its name: only then does `start` return.
        t.push(try channel.seal(Data(#"{"t":"pair.host","name":"my-mac"}"#.utf8)))
        let pairing = try await started
        #expect(progress.ticketMayBeUsed)
        #expect(pairing.words == channel.fingerprint && pairing.hostName == "my-mac")
        try await pairing.confirm()
        let confirm = try #require(try channel.open(try await t.next()))
        #expect(try JSONSerialization.jsonObject(with: confirm) as? [String: AnyHashable] == ["t": "pair.confirm", "ok": true])

        func paired(
            box: P256.KeyAgreement.PublicKey = boxKey, discovery: Any? = Base64URL.encode(discoveryKey), epoch: Any? = 3
        ) -> [String: Any] {
            var host: [String: Any] = [
                "id": link.hostID.text, "name": "mac", "box_key": Base64URL.encode(box.x963Representation),
            ]
            host["discovery_key"] = discovery
            host["discovery_epoch"] = epoch
            host["enrollment"] = 1_765_600_000_000
            return ["t": "paired", "ok": true, "host": host]
        }
        let response: [String: Any] = switch answer {
        case .confirmed: paired()
        case .refused: ["t": "paired", "ok": false, "message": "the request didn't check out"]
        case .badConfirmation:
            ["t": "paired", "ok": false, "message": "the device sent something other than its confirmation",
             "detail": ["code": "bad_confirmation"]]
        case .cancelledAtMac:
            ["t": "paired", "ok": false, "code": "cancelled", "message": "not confirmed at the Mac",
             "detail": ["code": "not_confirmed_at_mac"]]
        case .cancelledOnDevice:
            ["t": "paired", "ok": false, "code": "cancelled", "message": "cancelled on the device",
             "detail": ["code": "cancelled_on_device"]]
        case .expired: ["t": "paired", "ok": false, "code": "expired", "message": "the pairing timed out"]
        case .otherBoxKey: paired(box: P256.KeyAgreement.PrivateKey().publicKey)
        case .shortDiscoveryKey: paired(discovery: Base64URL.encode(Data(count: 16)))
        case .numericDiscoveryKey: paired(discovery: 5)
        case .noDiscoveryKey: paired(discovery: nil)
        case .noEpoch: paired(epoch: nil)
        case .zeroEpoch: paired(epoch: 0)
        case .textEpoch: paired(epoch: "3")
        }
        t.push(try channel.seal(JSONSerialization.data(withJSONObject: response)))
        switch answer {
        case .confirmed:
            let host = try await pairing.outcome()
            #expect(host.id == link.hostID && host.name == "mac" && host.discoveryKey == discoveryKey)
            #expect(host.discoveryEpoch == 3)
            #expect(host.boxKey.x963Representation == boxKey.x963Representation)
            #expect(host.enrollment == 1_765_600_000_000)
        case .refused:
            await #expect(throws: ConnectionError.pairingRefused(MacText("the request didn't check out"))) { try await pairing.outcome() }
        case .badConfirmation:
            let why = MacText("the device sent something other than its confirmation", detail: .object(["code": .string("bad_confirmation")]))
            await #expect(throws: ConnectionError.pairingRefused(why)) { try await pairing.outcome() }
        case .cancelledAtMac:
            await #expect(throws: ConnectionError.pairingCancelled) { try await pairing.outcome() }
        case .cancelledOnDevice:
            let why = MacText("cancelled on the device", detail: .object(["code": .string("cancelled_on_device")]))
            await #expect(throws: ConnectionError.pairingRefused(why)) { try await pairing.outcome() }
            #expect(ConnectionError.pairingCancelled.userText == "Cancelled on the Mac.")
        case .expired:
            await #expect(throws: ConnectionError.pairingRefused(MacText("the pairing timed out"))) { try await pairing.outcome() }
        case .otherBoxKey:
            await #expect(throws: ConnectionError.unexpected("the daemon answered with another box key")) {
                try await pairing.outcome()
            }
        case .shortDiscoveryKey, .noDiscoveryKey, .noEpoch, .zeroEpoch:
            await #expect(throws: ConnectionError.unexpected("the daemon's discovery key is missing or invalid")) {
                try await pairing.outcome()
            }
        case .numericDiscoveryKey, .textEpoch:
            await #expect(throws: ConnectionError.unexpected("expected paired from the daemon")) {
                try await pairing.outcome()
            }
        }
    }

    /// A pairing as far as `pair.host`: the pairing, the host's end of its channel, and the
    /// transport.
    func pairingShown(hostName: String = "mac") async throws -> (Pairing, Channel, MemoryTransport, PairingLink) {
        let ticket = Data(repeating: 5, count: 32)
        let link = try pairingLink(ticket, boxKey: P256.KeyAgreement.PrivateKey().publicKey)
        let t = MemoryTransport()
        async let started = Pairing.start(link, keys: device.deviceKeys, name: "phone", model: "test", over: t)
        let channel = try await answerHandshake(t, check: .ticket(ticket))
        _ = try channel.open(try await t.next())  // pair
        t.push(try channel.seal(Data(#"{"t":"pair.host","name":"\#(hostName)"}"#.utf8)))
        return (try await started, channel, t, link)
    }

    func pairedAnswer(_ link: PairingLink) throws -> Data {
        let host: [String: Any] = [
            "id": link.hostID.text, "name": "mac", "box_key": Base64URL.encode(link.boxKey.x963Representation),
            "discovery_key": Base64URL.encode(Data(repeating: 6, count: 32)), "discovery_epoch": 1,
            "enrollment": 1_765_600_000_000,
        ]
        return try JSONSerialization.data(withJSONObject: ["t": "paired", "ok": true, "host": host])
    }

    func decision(_ channel: Channel, _ t: MemoryTransport) async throws -> [String: AnyHashable]? {
        try JSONSerialization.jsonObject(with: try #require(try channel.open(try await t.next()))) as? [String: AnyHashable]
    }

    @Test func theMacCancellingBeforeItShowsTheWordsFailsTheStart() async throws {
        let ticket = Data(repeating: 5, count: 32)
        let link = try pairingLink(ticket, boxKey: P256.KeyAgreement.PrivateKey().publicKey)
        let t = MemoryTransport()
        let keys = device.deviceKeys
        let started = Task { () async throws(ConnectionError) -> Pairing in
            try await Pairing.start(link, keys: keys, name: "phone", model: "test", over: t)
        }
        let channel = try await answerHandshake(t, check: .ticket(ticket))
        _ = try await t.next()  // pair
        t.push(try channel.seal(Data(#"{"t":"paired","ok":false,"code":"cancelled","message":"not confirmed at the Mac"}"#.utf8)))
        await #expect(throws: ConnectionError.pairingCancelled) { try await started.value }
    }

    /// A Mac of revisions this app doesn't speak, as it pairs: it refuses the request
    /// itself, or names itself with revisions this app doesn't speak, and the pairing is
    /// given up with a cancel.
    @Test func pairingWithAMacOfOtherRevisionsSaysWhichToUpdate() async throws {
        // The cancel names the side that is too old, for the Mac's pairing window.
        let cases: [(String, ConnectionError, String?)] = [
            (#"{"t":"paired","ok":false,"code":"outdated","message":"denrei on this device is too old for this Mac; update it","detail":{"code":"app_too_old"},"rev":3,"min_rev":2}"#,
             .outdated(.app), nil),
            (#"{"t":"paired","ok":false,"code":"outdated","message":"x","detail":{"code":"mac_too_old"}}"#,
             .outdated(.mac(name: nil)), nil),
            (#"{"t":"pair.host","name":"my-mac","rev":2,"min_rev":2}"#, .outdated(.app), "app_too_old"),
            (#"{"t":"pair.host","name":"my-mac","rev":0,"min_rev":0}"#, .outdated(.mac(name: "my-mac")), "mac_too_old"),
        ]
        for (answer, expected, cancel) in cases {
            let ticket = Data(repeating: 5, count: 32)
            let link = try pairingLink(ticket, boxKey: P256.KeyAgreement.PrivateKey().publicKey)
            let t = MemoryTransport()
            let keys = device.deviceKeys
            let started = Task { () async throws(ConnectionError) -> Pairing in
                try await Pairing.start(link, keys: keys, name: "phone", model: "test", over: t)
            }
            let channel = try await answerHandshake(t, check: .ticket(ticket))
            _ = try channel.open(try await t.next())  // pair
            t.push(try channel.seal(Data(answer.utf8)))
            await #expect(throws: expected) { try await started.value }
            if let cancel {
                #expect(try await decision(channel, t)
                    == ["t": "pair.confirm", "ok": false, "code": "outdated", "detail": ["code": cancel] as [String: AnyHashable]])
            }
        }
    }

    @Test func aStartWithoutPairHostFails() async throws {
        let ticket = Data(repeating: 5, count: 32)
        let link = try pairingLink(ticket, boxKey: P256.KeyAgreement.PrivateKey().publicKey)
        let t = MemoryTransport()
        let keys = device.deviceKeys
        let started = Task { () async throws(ConnectionError) -> Pairing in
            try await Pairing.start(link, keys: keys, name: "phone", model: "test", over: t)
        }
        let channel = try await answerHandshake(t, check: .ticket(ticket))
        _ = try await t.next()  // pair
        // The answer without the Mac having shown the words first.
        t.push(try channel.seal(try pairedAnswer(link)))
        await #expect(throws: ConnectionError.unexpected("expected pair.host from the daemon")) { try await started.value }
    }

    @Test func theMacConfirmingFirstStillWaitsForWordsMatchHere() async throws {
        let (pairing, channel, t, link) = try await pairingShown()
        // The Mac confirmed: nothing comes until this device does too. A daemon that answers
        // anyway isn't taken.
        t.push(try channel.seal(try pairedAnswer(link)))
        await #expect(throws: ConnectionError.unexpected("the daemon paired before the words were confirmed on this device")) {
            try await pairing.outcome()
        }
    }

    @Test func theDeviceConfirmingFirstWaitsForTheMac() async throws {
        let (pairing, channel, t, link) = try await pairingShown()
        let outcome = Task { try await pairing.outcome() }
        try await pairing.confirm()
        #expect(try await decision(channel, t) == ["t": "pair.confirm", "ok": true])
        try await Task.sleep(for: .milliseconds(50))
        // Waiting for the Mac.
        #expect(t.toDevice.ended == nil)
        t.push(try channel.seal(try pairedAnswer(link)))
        let host = try await outcome.value
        #expect(host.id == link.hostID && host.enrollment == 1_765_600_000_000)
    }

    @Test func theMacCancellingAfterWordsMatchHere() async throws {
        let (pairing, channel, t, _) = try await pairingShown()
        try await pairing.confirm()
        _ = try await decision(channel, t)
        t.push(try channel.seal(Data(#"{"t":"paired","ok":false,"code":"cancelled","message":"not confirmed at the Mac"}"#.utf8)))
        await #expect(throws: ConnectionError.pairingCancelled) { try await pairing.outcome() }
    }

    @Test func aCancelBeforeWordsMatchIsSaidAndWaitsForNothing() async throws {
        let (pairing, channel, t, _) = try await pairingShown()
        let started = ContinuousClock.now
        #expect(await pairing.cancel() == nil)
        #expect(ContinuousClock.now - started < .seconds(1))
        #expect(try await decision(channel, t) == ["t": "pair.confirm", "ok": false])
        await #expect(throws: ConnectionError.closed) { try await pairing.outcome() }
    }

    @Test func aCancelAfterWordsMatchTakesAPairedThatCrossedIt() async throws {
        let (pairing, channel, t, link) = try await pairingShown()
        try await pairing.confirm()
        _ = try await decision(channel, t)
        async let cancelled = pairing.cancel()
        #expect(try await decision(channel, t) == ["t": "pair.confirm", "ok": false])
        // The Mac's confirmation crossed the cancel: its answer is the host to unpair again.
        t.push(try channel.seal(try pairedAnswer(link)))
        let crossed = await cancelled
        #expect(crossed?.id == link.hostID && crossed?.enrollment == 1_765_600_000_000)
    }

    @Test func aCancelAfterWordsMatchEndsWithTheDaemonsAnswer() async throws {
        let (pairing, channel, t, _) = try await pairingShown()
        try await pairing.confirm()
        _ = try await decision(channel, t)
        let started = ContinuousClock.now
        async let cancelled = pairing.cancel()
        #expect(try await decision(channel, t) == ["t": "pair.confirm", "ok": false])
        // The daemon took the cancel: no host crossed it, and nothing more is waited for.
        t.push(try channel.seal(Data(#"{"t":"paired","ok":false,"message":"cancelled on the device"}"#.utf8)))
        #expect(await cancelled == nil)
        #expect(ContinuousClock.now - started < .seconds(4))
    }

    @Test func wordsMatchAfterACancelStaysUnsaid() async throws {
        let (pairing, channel, t, _) = try await pairingShown()
        #expect(await pairing.cancel() == nil)
        await #expect(throws: ConnectionError.closed) { try await pairing.confirm() }
        #expect(try await decision(channel, t) == ["t": "pair.confirm", "ok": false])
        await #expect(throws: ConnectionError.closed, "nothing after the cancel") { try await t.next() }
    }

    @Test func givingUpBeforePairHostTellsTheMac() async throws {
        let ticket = Data(repeating: 5, count: 32)
        let link = try pairingLink(ticket, boxKey: P256.KeyAgreement.PrivateKey().publicKey)
        let t = MemoryTransport()
        let keys = device.deviceKeys
        let started = Task { () async throws(ConnectionError) -> Pairing in
            try await Pairing.start(link, keys: keys, name: "phone", model: "test", over: t)
        }
        let channel = try await answerHandshake(t, check: .ticket(ticket))
        _ = try channel.open(try await t.next())  // pair
        // Closed while the Mac may already show the words: it is told, as by a cancel.
        started.cancel()
        await #expect(throws: ConnectionError.closed) { try await started.value }
        #expect(try await decision(channel, t) == ["t": "pair.confirm", "ok": false])
        await #expect(throws: (any Error).self, "then the connection closes") { try await t.next() }
    }

    @Test func aRefusalBeforePairHostIsNotAnswered() async throws {
        let ticket = Data(repeating: 5, count: 32)
        let link = try pairingLink(ticket, boxKey: P256.KeyAgreement.PrivateKey().publicKey)
        let t = MemoryTransport()
        let keys = device.deviceKeys
        let started = Task { () async throws(ConnectionError) -> Pairing in
            try await Pairing.start(link, keys: keys, name: "phone", model: "test", over: t)
        }
        let channel = try await answerHandshake(t, check: .ticket(ticket))
        _ = try await t.next()  // pair
        t.push(try channel.seal(Data(#"{"t":"paired","ok":false,"code":"cancelled","message":"not confirmed at the Mac"}"#.utf8)))
        await #expect(throws: ConnectionError.pairingCancelled) { try await started.value }
        await #expect(throws: (any Error).self, "nothing more goes out") { try await t.next() }
    }

    /// A channel to the host up to its welcome (with `fields` in its `host`), and the host's
    /// end of it.
    func connectedForUnpairing(_ fields: String = #","enrollment":1765600000000"#) async throws -> (ChannelSession.Connected, Channel, MemoryTransport) {
        let t = MemoryTransport()
        let (host, keys, hello) = (host, device.deviceKeys, hello)
        let connecting = Task { () async throws(ConnectionError) -> ChannelSession.Connected in
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, over: t)
        }
        let channel = try await answerHandshake(t, check: .key(device.signing.publicKey))
        _ = try channel.open(try await t.next())  // hello
        t.push(try channel.seal(Data(#"{"t":"welcome","host":{"name":"mac","version":"1"\#(fields)},"clock":1,"sessions":[]}"#.utf8)))
        return (try await connecting.value, channel, t)
    }

    @Test func aForgottenMacIsUnpairedOnAChannelOpenedForThat() async throws {
        let (connected, channel, t) = try await connectedForUnpairing()
        let sent = Task { () async throws(ConnectionError) -> UnpairChannel.Outcome in
            try await UnpairChannel.send(on: connected, enrollment: 1_765_600_000_000, still: { true })
        }
        #expect(try await decision(channel, t) == ["t": "unpaired"])
        // What the welcome started goes by; an acknowledgement of another enrollment too.
        t.push(try channel.seal(Data(#"{"t":"caught_up"}"#.utf8)))
        t.push(try channel.seal(Data(#"{"t":"unpaired.ack","enrollment":7}"#.utf8)))
        t.push(try channel.seal(Data(#"{"t":"unpaired.ack","enrollment":1765600000000}"#.utf8)))
        #expect(try await sent.value == .acknowledged)
        await #expect(throws: (any Error).self, "the channel closes") { try await t.next() }
    }

    @Test func aLaterEnrollmentIsNotUnpaired() async throws {
        let (connected, _, t) = try await connectedForUnpairing(#","enrollment":1765600000001"#)
        #expect(try await UnpairChannel.send(on: connected, enrollment: 1_765_600_000_000, still: { true }) == .gone)
        await #expect(throws: (any Error).self, "nothing goes out") { try await t.next() }
    }

    @Test func withoutEnrollmentsToCompareNothingIsUnpaired() async throws {
        let (connected, _, t) = try await connectedForUnpairing("")
        await #expect(throws: ConnectionError.unexpected("the welcome names no enrollment")) {
            try await UnpairChannel.send(on: connected, enrollment: 1_765_600_000_000, still: { true })
        }
        await #expect(throws: (any Error).self, "nothing goes out") { try await t.next() }
        let legacy = PairedHost(key: hostSigner.publicKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                                discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1))
        await #expect(throws: ConnectionError.unexpected("no enrollment held for the Mac")) {
            try await UnpairChannel.send(to: legacy, keys: device.deviceKeys, app: .init(version: "test"), browsing: .milliseconds(10))
        }
    }

    @Test func aPairingKeptMeanwhileIsNotUnpaired() async throws {
        let (connected, channel, t) = try await connectedForUnpairing()
        await #expect(throws: ConnectionError.closed) {
            try await UnpairChannel.send(on: connected, enrollment: 1_765_600_000_000, still: { false })
        }
        // At most the channel's acknowledgement of the welcome, then the close.
        while let frame = try? await t.next() {
            #expect(try channel.open(frame).map { String(decoding: $0, as: UTF8.self) }?.contains("unpaired") != true)
        }
    }

    @Test func anUnansweredUnpairingSettlesNothing() async throws {
        let (connected, channel, t) = try await connectedForUnpairing()
        let sent = Task { () async throws(ConnectionError) -> UnpairChannel.Outcome in
            try await UnpairChannel.send(on: connected, enrollment: 1_765_600_000_000, still: { true })
        }
        #expect(try await decision(channel, t) == ["t": "unpaired"])
        t.close(.closed)
        await #expect(throws: ConnectionError.self) { try await sent.value }
    }

    @Test func aMacThatRemovedThisDeviceSaysSoInsteadOfWelcome() async throws {
        let (session, host, t) = try await open()
        let opened = ChannelSession.Opened(session: session, address: nil, path: .local)
        let hello = hello
        let connected = Task { () async throws(ConnectionError) -> ChannelSession.Connected in
            try await ChannelSession.welcome(opened, hello: hello)
        }
        _ = try #require(try host.open(try await t.next()))  // hello
        t.push(try host.seal(Data(#"{"t":"unpaired","enrollment":1765600000000}"#.utf8)))
        // Acknowledged on the channel, as of that enrollment.
        let ack = try #require(try host.open(try await t.next()))
        #expect(try JSONSerialization.jsonObject(with: ack) as? [String: AnyHashable] == ["t": "unpaired.ack", "enrollment": 1_765_600_000_000])
        await #expect(throws: ConnectionError.unpaired(enrollment: 1_765_600_000_000)) { try await connected.value }
        #expect(ConnectionError.unpaired(enrollment: 1).refusal == nil)
    }

    /// The app says which revisions it speaks; a `welcome` without them is the daemon's
    /// revision 1.
    @Test func helloSaysTheAppsRevisions() async throws {
        let (session, host, t) = try await open()
        let opened = ChannelSession.Opened(session: session, address: nil, path: .local)
        let hello = hello
        let connected = Task { () async throws(ConnectionError) -> ChannelSession.Connected in
            try await ChannelSession.welcome(opened, hello: hello)
        }
        let sent = try #require(try host.open(try await t.next()))
        let fields = try #require(try JSONSerialization.jsonObject(with: sent) as? [String: Any])
        #expect(fields["rev"] as? Int == 1 && fields["min_rev"] as? Int == 1)
        t.push(try host.seal(Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1"}}"#.utf8)))
        #expect(try await connected.value.revision == 1)
    }

    /// A daemon of revisions this app doesn't speak: refused by the daemon itself, or seen in
    /// its `welcome`, the outcome says which side to update.
    @Test func aMacOfRevisionsTheAppDoesntSpeakSaysWhichToUpdate() async throws {
        let cases: [(String, ConnectionError)] = [
            // The daemon refuses an app too old for it, or one too new.
            (#"{"t":"refused","code":"outdated","message":"denrei on this device is too old for this Mac; update it","detail":{"code":"app_too_old"},"rev":3,"min_rev":2}"#,
             .outdated(.app)),
            (#"{"t":"refused","code":"outdated","message":"x","detail":{"code":"mac_too_old"},"rev":1,"min_rev":1}"#,
             .outdated(.mac(name: nil))),
            // A refusal this version doesn't know: the Mac's words.
            (#"{"t":"refused","code":"brand_new","message":"something new","detail":{"code":"brand_new"}}"#,
             .macRefused(MacText("something new", detail: .object(["code": .string("brand_new")])))),
            // A daemon that answers all the same: one speaking only revision 2, and one at 0.
            (#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"9"},"rev":2,"min_rev":2}"#,
             .outdated(.app)),
            (#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"0"},"rev":0,"min_rev":0}"#,
             .outdated(.mac(name: nil))),
        ]
        for (answer, expected) in cases {
            let (session, host, t) = try await open()
            let opened = ChannelSession.Opened(session: session, address: nil, path: .local)
            let hello = hello
            let connected = Task { () async throws(ConnectionError) -> ChannelSession.Connected in
                try await ChannelSession.welcome(opened, hello: hello)
            }
            _ = try #require(try host.open(try await t.next()))  // hello
            t.push(try host.seal(Data(answer.utf8)))
            await #expect(throws: expected) { try await connected.value }
        }
        // A newer daemon that still speaks revision 1.
        let (session, host, t) = try await open()
        let opened = ChannelSession.Opened(session: session, address: nil, path: .local)
        let hello = hello
        let connected = Task { () async throws(ConnectionError) -> ChannelSession.Connected in
            try await ChannelSession.welcome(opened, hello: hello)
        }
        _ = try #require(try host.open(try await t.next()))
        t.push(try host.seal(Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"9"},"rev":2,"min_rev":1,"brand_new":{}}"#.utf8)))
        #expect(try await connected.value.revision == 1)
    }

    /// What each side to update reads as, and a handshake abort that names one.
    @Test func anOutdatedSideIsNamed() {
        #expect(ConnectionError.outdated(.app).userText == "Update Denrei on this iPhone.")
        #expect(ConnectionError.outdated(.mac(name: "my-mac")).userText == "Update Denrei for Mac on my-mac.")
        let newer = ConnectionError.channel(.aborted("handshake version 2 is newer than this Mac's denrei; update denrei for Mac"))
        #expect(newer.outdated == .mac(name: nil))
        let older = ConnectionError.channel(.aborted("handshake version 0 is too old for this Mac; update denrei on the device"))
        #expect(older.outdated == .app)
        #expect(ConnectionError.channel(.aborted("handshake version 2 is evil")).outdated == nil)
        #expect(ConnectionError.refusalReason("handshake version 2 is newer than this Mac's denrei; update denrei for Mac") == "Denrei for Mac is too old")
        #expect(ConnectionError.closed.outdated == nil)
    }

    @Test func anUnpairedOfAnotherEnrollmentIsntAcknowledged() async throws {
        let (session, host, t) = try await open()
        let opened = ChannelSession.Opened(session: session, address: nil, path: .local)
        let hello = hello
        let connected = Task { () async throws(ConnectionError) -> ChannelSession.Connected in
            try await ChannelSession.welcome(opened, hello: hello, enrollment: 1_765_600_000_000)
        }
        _ = try #require(try host.open(try await t.next()))  // hello
        t.push(try host.seal(Data(#"{"t":"unpaired","enrollment":7}"#.utf8)))
        // Not this device's pairing: the channel ends, and nothing says it was taken.
        await #expect(throws: ConnectionError.unpaired(enrollment: 7)) { try await connected.value }
        await #expect(throws: (any Error).self) { try await t.next() }
    }

    @Test func anUnpairedAckOnTheChannelNamesItsEnrollment() throws {
        guard case .unpairedAck(let enrollment) = try ServerMessage(json: Data(#"{"t":"unpaired.ack","enrollment":7}"#.utf8))
        else { throw DenreiError.malformed("unpaired.ack") }
        #expect(enrollment == 7)
    }

    @Test func welcomeAndHostUpdateTheDiscoveryKey() throws {
        var host = host
        let key = Data(repeating: 8, count: 32)
        func welcome(_ fields: String) throws -> DiscoveryKey? {
            let json = #"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1""# + fields + "}}"
            guard case .welcome(let w) = try ServerMessage(json: Data(json.utf8)) else { throw DenreiError.malformed("welcome") }
            return w.host.discoveryKey
        }
        func update(_ fields: String) throws -> DiscoveryKey? {
            guard case .host(let h) = try ServerMessage(json: Data((#"{"t":"host""# + fields + "}").utf8)) else {
                throw DenreiError.malformed("host")
            }
            return h.discoveryKey
        }
        let text = Base64URL.encode(key)
        #expect(!host.update(discoveryKey: try welcome("")), "absent: kept")
        #expect(!host.update(discoveryKey: try welcome(#","discovery_key":"AAAA","discovery_epoch":2"#)), "invalid: ignored")
        #expect(try welcome(#","discovery_key":"\#(text)""#) == nil, "without its epoch: ignored")
        #expect(try welcome(#","discovery_key":"\#(text)","discovery_epoch":0"#) == nil, "epoch 0: ignored")
        #expect(host.update(discoveryKey: try welcome(#","discovery_key":"\#(text)","discovery_epoch":2"#)))
        #expect(host.discoveryKey == key && host.discoveryEpoch == 2)
        // The enrollment, kept from every welcome.
        guard case .welcome(let w) = try ServerMessage(json: Data(
            #"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","enrollment":1765600000123}}"#.utf8))
        else { throw DenreiError.malformed("welcome") }
        #expect(w.host.enrollment == 1_765_600_000_123)
        let changed = host.update(enrollment: w.host.enrollment)
        #expect(changed && host.enrollment == 1_765_600_000_123)
        #expect(!host.update(discoveryKey: try update(#","discovery_key":"\#(text)","discovery_epoch":2"#)), "unchanged")
        #expect(!host.update(discoveryKey: try update("")), "absent: unchanged")
        let next = Data(repeating: 9, count: 32)
        let nextText = Base64URL.encode(next)
        #expect(!host.update(discoveryKey: try update(#","discovery_key":"\#(nextText)","discovery_epoch":1"#)), "older: ignored")
        #expect(host.discoveryKey == key)
        #expect(host.update(discoveryKey: try update(#","discovery_key":"\#(nextText)","discovery_epoch":3"#)))
        #expect(host.discoveryKey == next && host.discoveryEpoch == 3)
        guard case .caughtUp = try ServerMessage(json: Data(#"{"t":"caught_up"}"#.utf8)) else {
            Issue.record("caught_up"); return
        }
        #expect(host.update(reachedAt: "192.168.1.5:7400") && host.lastAddress == "192.168.1.5:7400")
        #expect(!host.update(reachedAt: nil) && !host.update(reachedAt: "192.168.1.5:7400"))
    }
}
