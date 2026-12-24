import Foundation
import Testing

@testable import DenreiControl

@Suite(.timeLimit(.minutes(1))) struct ControlClientTests {
    @Test func cliRequestIsOneLineAndReadsTheResult() async throws {
        let requests = Inbox<String>()
        let daemon = try FakeDaemon { conn in
            guard let line = conn.readLine() else { return }
            requests.append(line)
            conn.result(output: ["version": "1.2.3"], message: "hi")
        }
        let reply = try await daemon.client.cli("ping")
        #expect(reply.output?["version"]?.stringValue == "1.2.3")
        #expect(reply.message == "hi")
        #expect(reply.peerPID == getpid())
        let line = try #require(await requests.next())
        let request = try JSONValue.parse(Data(line.utf8))
        #expect(request == ["type": "cli", "cmd": "ping", "args": [:]])
    }

    @Test func interimMessagesComeBeforeTheResult() async throws {
        let daemon = try FakeDaemon { conn in
            _ = conn.readLine()
            // Two messages in one write, and one split across writes.
            conn.write("{\"type\":\"progress\",\"n\":1}\n{\"type\":\"progress\",\"n\":2}\n{\"type\":\"res")
            usleep(20_000)
            conn.write("ult\",\"output\":{}}\n")
        }
        let reply = try await daemon.client.request(["type": "cli", "cmd": "x"])
        #expect(reply.interim.map { $0["n"]?.intValue } == [1, 2])
        #expect(reply.output == [:])
    }

    @Test func aLastLineWithoutNewlineCounts() async throws {
        let daemon = try FakeDaemon { conn in
            _ = conn.readLine()
            conn.write("{\"type\":\"result\",\"message\":\"done\"}")
        }
        let reply = try await daemon.client.cli("ping")
        #expect(reply.message == "done")
        #expect(reply.output == nil)
    }

    @Test func anAppRequestTheDaemonCannotReadIsUnsupported() async throws {
        // A daemon without the app's requests can't parse them and drops the connection.
        let daemon = try FakeDaemon { conn in _ = conn.readLine() }
        await #expect(throws: ControlError.unsupported("status")) {
            _ = try await daemon.client.app("status")
        }
        // A CLI request dropped like that is just closed.
        await #expect(throws: ControlError.closed) {
            _ = try await daemon.client.cli("ping")
        }
    }

    @Test func unknownCommandsAreUnsupported() async throws {
        let daemon = try FakeDaemon { conn in
            let cmd = conn.readJSON()?["cmd"]?.stringValue ?? ""
            if cmd.hasPrefix("devices.") {
                conn.result(
                    output: ["error": .string("unknown command: \(cmd)")],
                    message: "unknown command: \(cmd)")
            } else {
                conn.result(message: "unknown command: \(cmd)")
            }
        }
        await #expect(throws: ControlError.unsupported("brand_new")) {
            _ = try await daemon.client.app("brand_new")
        }
        await #expect(throws: ControlError.unsupported("devices.nope")) {
            _ = try await daemon.client.cli("devices.nope")
        }
    }

    @Test func errorsInTheOutputAreFailures() async throws {
        let daemon = try FakeDaemon { conn in
            _ = conn.readLine()
            conn.result(output: ["error": "no paired device \"x\""], message: "no paired device \"x\"")
        }
        await #expect(throws: ControlError.failed("no paired device \"x\"")) {
            try await daemon.client.revokeDevice(id: "x")
        }
    }

    @Test func noSocketMeansNotRunning() async throws {
        let client = ControlClient(socketPath: NSTemporaryDirectory() + "denrei-missing.sock")
        await #expect(throws: ControlError.notRunning) {
            _ = try await client.ping()
        }
        let daemon = try FakeDaemon { _ in }
        daemon.stop()
        await #expect(throws: ControlError.notRunning) {
            _ = try await daemon.client.ping()
        }
    }

    @Test func aSilentDaemonTimesOut() async throws {
        let release = Inbox<Void>()
        let daemon = try FakeDaemon { conn in
            _ = conn.readLine()
            _ = conn.readLine()  // until the client gives up
            release.append(())
        }
        var client = daemon.client
        client.timeout = .milliseconds(200)
        let start = ContinuousClock.now
        await #expect(throws: ControlError.timedOut) {
            _ = try await client.ping()
        }
        #expect(ContinuousClock.now - start < .seconds(2))
        #expect(await release.next() != nil)
    }

    @Test func aDaemonThatDoesntReadTimesOut() async throws {
        let daemon = try FakeDaemon { _ in
            // Accepts, never reads: the client's write fills the socket buffer.
            usleep(1_500_000)
        }
        var client = daemon.client
        client.timeout = .milliseconds(300)
        let big = JSONValue.string(String(repeating: "x", count: 2 * 1024 * 1024))
        let start = ContinuousClock.now
        await #expect(throws: ControlError.timedOut) {
            _ = try await client.request(["type": "cli", "cmd": "x", "args": ["blob": big]])
        }
        #expect(ContinuousClock.now - start < .seconds(1))
    }

    @Test func aDaemonThatReadsSlowlyStillTimesOut() async throws {
        let daemon = try FakeDaemon { conn in
            // Keeps taking a little, so the socket never stays full for long.
            conn.drainSlowly(for: .seconds(2))
        }
        var client = daemon.client
        client.timeout = .milliseconds(200)
        let big = JSONValue.string(String(repeating: "x", count: 8 * 1024 * 1024))
        let start = ContinuousClock.now
        await #expect(throws: ControlError.timedOut) {
            _ = try await client.request(["type": "cli", "cmd": "x", "args": ["blob": big]])
        }
        #expect(ContinuousClock.now - start < .milliseconds(500))
    }

    @Test func aRequestMeantForAnotherDaemonIsNotSent() async throws {
        let requests = Inbox<JSONValue>()
        let daemon = try FakeDaemon { conn in
            if let r = conn.readJSON() { requests.append(r) }
            conn.result()
        }
        let me = try #require(ProcessIdentity.of(getpid()))
        // The same PID, started at another time: another process.
        await #expect(throws: ControlError.daemonChanged) {
            _ = try await daemon.client.request(
                ["type": "app", "cmd": "x", "args": ["n": 1]], peer: ProcessIdentity(pid: me.pid, started: me.started + 1))
        }
        // The fake daemon runs in this process.
        _ = try await daemon.client.request(["type": "app", "cmd": "x", "args": ["n": 2]], peer: me)
        #expect(await requests.next()?["args"] == ["n": 2])
        #expect(await requests.next(timeout: .milliseconds(100)) == nil)
    }

    @Test func aBadReplyIsReported() async throws {
        let daemon = try FakeDaemon { conn in
            _ = conn.readLine()
            conn.write("not json\n")
        }
        await #expect {
            _ = try await daemon.client.ping()
        } throws: { error in
            if case ControlError.badReply = error { true } else { false }
        }
    }

    @Test func statusFromTheAppRequest() async throws {
        let daemon = try FakeDaemon { conn in
            let r = conn.readJSON()
            #expect(r?["type"] == "app")
            conn.result(output: [
                "version": "0.2.0",
                "local": ["up": true, "port": 51234],
                "devices": 2,
                "pairing": false,
                "relay": ["state": "connected", "since": 1_800_000_000],
            ])
        }
        let status = try await daemon.client.status()
        #expect(status.version == "0.2.0")
        #expect(status.localPath == .up(port: 51234))
        #expect(status.devices == 2)
        #expect(status.pairingOpen == false)
        #expect(status.relay == .connected(since: Date(timeIntervalSince1970: 1_800_000_000)))
    }

    @Test func statusFromAnOlderDaemon() async throws {
        let daemon = try FakeDaemon { conn in
            let r = conn.readJSON()
            switch (r?["type"]?.stringValue, r?["cmd"]?.stringValue) {
            case ("cli", "ping"):
                conn.result(output: ["version": "0.1.0"])
            case ("cli", "local"):
                conn.result(output: ["port": 6000], message: "local path on TCP port 6000")
            case ("cli", "devices.list"):
                conn.result(output: [
                    "devices": [
                        ["id": "a", "name": "Phone", "model": "iPhone", "added_at": 1, "revoked": false,
                         "last_seen_at": nil],
                        ["id": "b", "name": "Old", "model": "iPad", "added_at": 2, "revoked": true,
                         "last_seen_at": 3],
                    ]
                ])
            default:
                break  // `app` requests: dropped, as an older daemon does
            }
        }
        let status = try await daemon.client.status()
        #expect(status.version == "0.1.0")
        #expect(status.localPath == .up(port: 6000))
        #expect(status.devices == 1)
        #expect(status.pairingOpen == nil)
        #expect(status.relay == .unknown)
    }

    @Test func statusShapes() {
        #expect(DaemonStatus(appStatus: ["local": false]).localPath == .down)
        #expect(DaemonStatus(appStatus: ["local": nil]).localPath == .down)
        #expect(DaemonStatus(appStatus: ["local": ["port": 7]]).localPath == .up(port: 7))
        #expect(DaemonStatus(appStatus: [:]).localPath == .unknown)
        #expect(DaemonStatus(appStatus: ["devices": [["id": "a"], ["id": "b", "revoked": true]]]).devices == 1)
        #expect(DaemonStatus(appStatus: ["relay": "connecting"]).relay == .connecting(reason: nil))
        #expect(DaemonStatus(appStatus: ["internet": ["enabled": true, "no_address": true]]).internetNoAddress)
        #expect(!DaemonStatus(appStatus: ["internet": ["enabled": true]]).internetNoAddress)
        #expect(!DaemonStatus(appStatus: [:]).internetNoAddress)
        #expect(
            DaemonStatus(appStatus: ["relay": ["state": "off", "reason": "local network only"]]).relay == .localOnly)
        #expect(
            DaemonStatus(appStatus: ["relay": ["state": "off", "reason": "no relay gateway"]]).relay
                == .off(reason: "no relay gateway"))
        #expect(
            DaemonStatus(appStatus: ["relay": ["state": "connecting", "reason": "no pong"]]).relay
                == .connecting(reason: "no pong"))
        #expect(DaemonStatus(appStatus: ["relay": ["state": "connected"]]).relay == .connected(since: nil))
        #expect(DaemonStatus(appStatus: ["relay": ["state": "brand new"]]).relay == .unknown)
        #expect(DaemonStatus(appStatus: ["pairing": ["open": true]]).pairingOpen == true)
        #expect(DaemonStatus(appStatus: [:]).outdated == [])
        #expect(
            DaemonStatus(appStatus: [
                "outdated": [
                    ["device": "iPad", "too_old": "device"], ["device": "iPhone", "too_old": "mac"],
                    ["device": "Watch", "too_old": "something new"], ["too_old": "mac"],
                ]
            ]).outdated == [.init(device: "iPad", tooOld: .device), .init(device: "iPhone", tooOld: .mac)])
        #expect(DaemonStatus(appStatus: [:]).installedPlugins == [])
        let remove = ["codex plugin remove denrei@denrei"]
        #expect(
            DaemonStatus(appStatus: [
                "installed_plugins": [
                    ["agent": "codex", "plugin": "denrei@denrei", "remove": .array(remove.map(JSONValue.string))],
                    ["agent": "claude", "plugin": "denrei@denrei"], ["agent": "claude", "remove": []],
                ]
            ]).installedPlugins == [.init(agent: "codex", remove: remove)])
        #expect(DaemonStatus(appStatus: [:]).continued == [])
        #expect(
            DaemonStatus(appStatus: [
                "continued": [
                    ["id": "1", "title": "Fix the build", "device": "iPhone", "at": 1_798_039_486_455],
                    ["id": "2", "device": "iPhone", "opened": true], ["title": "no id"],
                ]
            ]).continued == [
                .init(id: "1", title: "Fix the build", device: "iPhone"),
                .init(id: "2", title: nil, device: "iPhone", opened: true),
            ])
        // As the daemon writes it: the local path's port or null, the relay's connection time
        // in Unix seconds.
        let s = DaemonStatus(appStatus: [
            "version": "0.1.0", "local": ["port": 50000], "devices": 1, "pairing": true,
            "relay": ["state": "connected", "since": 1_900_000_000],
        ])
        #expect(s.localPath == .up(port: 50000))
        #expect(s.devices == 1)
        #expect(s.pairingOpen == true)
        #expect(s.relay == .connected(since: Date(timeIntervalSince1970: 1_900_000_000)))
        let off = DaemonStatus(appStatus: [
            "local": nil, "devices": 0, "pairing": false,
            "relay": ["state": "off", "reason": "this Mac has no host keys"],
        ])
        #expect(off.localPath == .down)
        #expect(off.relay == .off(reason: "this Mac has no host keys"))
    }

    @Test func deviceConversationsFromResumeList() async throws {
        let daemon = try FakeDaemon { conn in
            #expect(conn.readJSON()?["cmd"] == "resume.list")
            conn.result(output: [
                "conversations": [
                    ["session": "claude:u1", "agent": "claude", "id": "u1", "title": "Fix the build",
                     "cwd": "/work/app", "device": "My iPhone", "held": "daemon", "busy": true,
                     "last_active_at": 5],
                    ["session": "claude:u2", "agent": "claude", "id": "u2", "cwd": "/work/lib",
                     "device": "My iPhone", "held": "mac", "busy": false],
                    ["session": "codex:t", "agent": "codex", "id": "t", "cwd": "/work/web",
                     "device": "My iPad", "held": "shared", "busy": false],
                    ["session": "claude:u3", "agent": "claude", "id": "u3", "cwd": "/work/doc",
                     "held": "released", "handoff": true],
                    ["session": "claude:u4", "agent": "claude", "id": "u4", "cwd": "/work/new",
                     "held": "daemon", "empty": true],
                    ["session": "claude:u5", "agent": "claude", "id": "u5", "cwd": "/work/bg",
                     "held": "daemon", "background": ["npm run dev"], "scheduled": true, "queued": 2],
                    ["session": "codex:e", "agent": "codex", "id": "e", "cwd": "/work/app2",
                     "held": "shared", "elsewhere": true, "busy": true],
                    ["session": "codex:a", "agent": "codex", "id": "a", "cwd": "/work/old",
                     "held": "shared", "archived": true],
                    ["agent": "claude"],
                ]
            ])
        }
        let list = try await daemon.client.deviceConversations()
        #expect(list.map(\.id) == [
            "claude:u1", "claude:u2", "codex:t", "claude:u3", "claude:u4", "claude:u5", "codex:e", "codex:a",
        ])
        #expect(list.map(\.name) == ["Fix the build", "lib", "web", "doc", "new", "bg", "app2", "old"])
        #expect(list.map(\.place) == [.daemon, .mac, .shared, .released, .daemon, .daemon, .shared, .shared])
        #expect(list.map(\.canOpen) == [true, false, true, false, false, true, false, false])
        #expect(list.first?.busy == true)
        // What a stop of the daemon ends: not a Codex turn, which goes on in Codex.
        #expect(list.map(\.stopLoses) == [true, false, false, false, false, true, false, false])
        #expect(list[5].background == ["npm run dev"] && list[5].scheduled && list[5].queued == 2)
    }

    @Test func noDeviceConversationsFromAnOlderDaemon() async throws {
        let daemon = try FakeDaemon { conn in
            _ = conn.readLine()
            conn.result(output: nil, message: "unknown command: resume.list")
        }
        #expect(try await daemon.client.deviceConversations() == [])
    }

    @Test func theResumeScriptQuotesWhatItRuns() {
        let text = ResumeScript.text(
            denrei: "/Applications/denrei for Mac.app/Contents/Helpers/denrei", session: "claude:u1",
            directory: "/Users/me/it's here", socket: "/Users/me/Library/Application Support/denrei/control.sock")
        #expect(
            text == """
                #!/bin/sh
                rm -f "$0"
                cd '/Users/me/it'\\''s here' 2>/dev/null
                DENREI_CONTROL_SOCK='/Users/me/Library/Application Support/denrei/control.sock' \
                exec '/Applications/denrei for Mac.app/Contents/Helpers/denrei' resume 'claude:u1'

                """)
    }

    @Test func anEditorNeverOpensTheScript() {
        let installed = ["com.apple.Terminal", "com.googlecode.iterm2"]
        let pick = { TerminalChoice.pick(chosen: $0, standard: $1, installed: installed) }
        #expect(pick(nil, "com.googlecode.iterm2") == "com.googlecode.iterm2")
        #expect(pick("com.apple.Terminal", "com.googlecode.iterm2") == "com.apple.Terminal")
        // The default for such files is an editor, or the one chosen was uninstalled.
        #expect(pick(nil, "com.microsoft.VSCode") == "com.apple.Terminal")
        #expect(pick("com.mitchellh.ghostty", "com.googlecode.iterm2") == "com.googlecode.iterm2")
        #expect(pick(nil, nil) == "com.apple.Terminal")
        #expect(TerminalChoice.pick(chosen: nil, standard: nil, installed: []) == "com.apple.Terminal")
    }

    @Test func theLogHasNoNamesOfConversations() {
        let s = DaemonStatus(
            version: "0.2.0", continued: [.init(id: "c1", title: "Secret client", device: "iPhone")])
        #expect(!s.logged.contains("Secret"))
        #expect(s.logged.contains("0.2.0") && s.logged.contains("c1"))
        #expect(s.continued.first?.title == "Secret client")
    }

    @Test func theCopiedCommandNamesTheBinary() {
        #expect(
            ResumeScript.command(
                denrei: "/Applications/denrei for Mac.app/Contents/Helpers/denrei", session: "claude:b3372839-fda9",
                socket: nil) == "'/Applications/denrei for Mac.app/Contents/Helpers/denrei' resume b3372839-fda9")
        #expect(
            ResumeScript.command(
                denrei: "/Applications/denrei for Mac.app/Contents/Helpers/denrei", session: "codex:019b", socket: "/tmp/a b/c.sock")
                == "DENREI_CONTROL_SOCK='/tmp/a b/c.sock' '/Applications/denrei for Mac.app/Contents/Helpers/denrei' resume 019b")
        #expect(ResumeScript.command(denrei: "denrei", session: "claude:a; rm", socket: nil) == "denrei resume 'a; rm'")
    }

    @Test func theResumeScriptIsCreatedTheUsersAloneAndOnce() throws {
        let dir = URL(filePath: NSTemporaryDirectory()).appending(path: "denrei-\(UUID().uuidString.prefix(8))")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let url = try ResumeScript.create("#!/bin/sh\n", named: "a.command", in: dir)
        let mode = try FileManager.default.attributesOfItem(atPath: url.path)[.posixPermissions] as? Int
        #expect(mode.map { $0 & 0o077 } == 0)
        #expect(mode.map { $0 & 0o100 } == 0o100)
        #expect(try String(contentsOf: url, encoding: .utf8) == "#!/bin/sh\n")
        #expect(throws: ControlError.self) { _ = try ResumeScript.create("x", named: "a.command", in: dir) }
    }

    @Test func devicesAreListedWithoutRevokedOnes() async throws {
        let requests = Inbox<JSONValue>()
        let daemon = try FakeDaemon { conn in
            guard let r = conn.readJSON() else { return }
            requests.append(r)
            switch r["cmd"]?.stringValue {
            case "devices.list":
                conn.result(output: [
                    "devices": [
                        ["id": "d1", "name": "iPhone", "model": "iPhone17,1", "added_at": 1_700_000_000_000,
                         "revoked": false, "last_seen_at": 1_700_000_060_000],
                        ["id": "d2", "name": "iPad", "model": "iPad", "added_at": 1_700_000_000_000,
                         "revoked": true, "last_seen_at": nil],
                    ]
                ])
            default:
                conn.result(output: [:], message: "ok")
            }
        }
        let devices = try await daemon.client.devices()
        #expect(
            devices == [
                Device(
                    id: "d1", name: "iPhone", model: "iPhone17,1",
                    addedAt: Date(timeIntervalSince1970: 1_700_000_000),
                    lastSeenAt: Date(timeIntervalSince1970: 1_700_000_060), revoked: false)
            ])
        _ = await requests.next()
        try await daemon.client.renameDevice(id: "d1", to: "Work phone")
        #expect(
            await requests.next()
                == ["type": "cli", "cmd": "devices.rename", "args": ["device": "d1", "name": "Work phone"]])
        try await daemon.client.revokeDevice(id: "d1")
        #expect(
            await requests.next() == ["type": "cli", "cmd": "devices.revoke", "args": ["device": "d1"]])
    }
}

@Suite(.timeLimit(.minutes(1))) struct PairingTests {
    static let words = ["apple", "brave", "cedar", "delta", "ember", "frost"]

    @Test func aPairingRunsToItsOutcome() async throws {
        let answers = Inbox<JSONValue>()
        let daemon = try FakeDaemon { conn in
            guard conn.readJSON() == ["type": "pair"] else { return }
            conn.send(["type": "pair_ticket", "link": "denrei://pair?v=2&t=x", "expires_in": 300])
            conn.send([
                "type": "pair_candidate", "name": "iPhone", "model": "iPhone17,1",
                "words": .array(Self.words.map { .string($0) }),
            ])
            guard let answer = conn.readJSON() else { return }
            answers.append(answer)
            conn.send(["type": "pair_done", "ok": true, "message": "paired iPhone", "detail": ["code": "paired", "name": "iPhone"]])
        }
        let session = try await daemon.client.pair()
        var it = session.events.makeAsyncIterator()
        #expect(try await it.next() == .ticket(link: "denrei://pair?v=2&t=x", expiresIn: 300))
        #expect(try await it.next() == .candidate(name: "iPhone", model: "iPhone17,1", words: Self.words))
        session.confirm(true)
        #expect(await answers.next() == ["type": "pair_confirm", "ok": true])
        #expect(try await it.next() == .done(ok: true, message: "paired iPhone", detail: ["code": "paired", "name": "iPhone"]))
        #expect(try await it.next() == nil)
    }

    @Test func cancellingEndsTheConnection() async throws {
        let ended = Inbox<Bool>()
        let daemon = try FakeDaemon { conn in
            _ = conn.readJSON()
            conn.send(["type": "pair_ticket", "link": "denrei://pair", "expires_in": 300])
            // The daemon cancels the ticket when the connection ends.
            ended.append(conn.readLine() == nil)
        }
        let session = try await daemon.client.pair()
        var it = session.events.makeAsyncIterator()
        _ = try await it.next()
        session.cancel()
        #expect(await ended.next() == true)
        await #expect(throws: ControlError.closed) {
            _ = try await it.next()
        }
    }

    @Test func aDroppedConnectionEndsTheEventsWithAnError() async throws {
        let daemon = try FakeDaemon { conn in
            _ = conn.readJSON()
            conn.send(["type": "pair_ticket", "link": "denrei://pair", "expires_in": 300])
        }
        let session = try await daemon.client.pair()
        var it = session.events.makeAsyncIterator()
        _ = try await it.next()
        await #expect(throws: ControlError.closed) {
            _ = try await it.next()
        }
    }

    @Test func anExpiredTicketIsAnOutcome() async throws {
        let daemon = try FakeDaemon { conn in
            _ = conn.readJSON()
            conn.send(["type": "pair_ticket", "link": "denrei://pair", "expires_in": 1])
            conn.send(["type": "pair_done", "ok": false, "message": "the pairing ticket expired"])
        }
        let session = try await daemon.client.pair()
        var events: [PairEvent] = []
        for try await e in session.events { events.append(e) }
        #expect(events.last == .done(ok: false, message: "the pairing ticket expired"))
    }
}

@Suite struct ValueTests {
    @Test func numbersAndFlagsStayApart() throws {
        let v = try JSONValue.parse(Data(#"{"a":true,"b":1,"c":1.5,"d":null,"e":"x","f":[false]}"#.utf8))
        #expect(v == ["a": true, "b": 1, "c": 1.5, "d": nil, "e": "x", "f": [false]])
        let back = try JSONValue.parse(try v.line())
        #expect(back == v)
    }

    @Test func linesAreSingleLines() throws {
        let line = try JSONValue.object(["text": "two\nlines", "url": "https://x/y"]).line()
        let text = String(decoding: line, as: UTF8.self)
        #expect(text.filter { $0 == "\n" }.count == 1)
        #expect(text.hasSuffix("\n"))
        #expect(text.contains("https://x/y"))
    }

    @Test func pathsFollowTheDaemon() {
        let home = DaemonPaths.resolve(environment: ["HOME": "/Users/u"])
        #expect(home.socket.path == "/Users/u/Library/Application Support/denrei/control.sock")
        #expect(home.logs.path == "/Users/u/Library/Logs/denrei")
        let moved = DaemonPaths.resolve(environment: ["HOME": "/Users/u", "DENREI_HOME": "/tmp/r"])
        #expect(moved.socket.path == "/tmp/r/control.sock")
        #expect(moved.logs.path == "/tmp/r/logs")
        let sock = DaemonPaths.resolve(environment: ["HOME": "/Users/u", "DENREI_CONTROL_SOCK": "/tmp/s.sock"])
        #expect(sock.socket.path == "/tmp/s.sock")
        #expect(sock.data.path == "/Users/u/Library/Application Support/denrei")
    }
}
