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
        await #expect(throws: ControlError.unsupported("push_token")) {
            _ = try await daemon.client.app("push_token")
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

    @Test func aPushMeantForAnotherDaemonIsNotSent() async throws {
        let requests = Inbox<JSONValue>()
        let daemon = try FakeDaemon { conn in
            if let r = conn.readJSON() { requests.append(r) }
            conn.result()
        }
        let me = try #require(ProcessIdentity.of(getpid()))
        // The same PID, started at another time: another process.
        await #expect(throws: ControlError.daemonChanged) {
            try await daemon.client.sendPush(["n": 1], to: ProcessIdentity(pid: me.pid, started: me.started + 1))
        }
        // The fake daemon runs in this process.
        try await daemon.client.sendPush(["n": 2], to: me)
        #expect(await requests.next()?["args"]?["payload"] == ["n": 2])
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

    @Test func pushTokenArguments() async throws {
        let requests = Inbox<JSONValue>()
        let daemon = try FakeDaemon { conn in
            if let r = conn.readJSON() { requests.append(r) }
            conn.result(output: [:])
        }
        var registration = PushRegistration(
            token: Data([0x00, 0xAB, 0x7F, 0xFF]), environment: .sandbox,
            topic: "com.example.denrei.mac", gateway: "https://gateway.example.invalid")
        let now = Date(timeIntervalSince1970: 1_800_000_000)
        #expect(try await daemon.client.sendPushToken(registration, now: now) == ProcessIdentity.of(getpid()))
        #expect(
            await requests.next()
                == [
                    "type": "app", "cmd": "push_token",
                    "args": [
                        "token": "00ab7fff", "env": "sandbox", "topic": "com.example.denrei.mac",
                        "gateway": "https://gateway.example.invalid", "not_after": 1_800_000_005_000,
                    ],
                ])
        // A failed registration: no token at all.
        registration.token = nil
        try await daemon.client.sendPushToken(registration)
        let args = try #require(await requests.next()?["args"]?.objectValue)
        #expect(args["token"] == nil)
        #expect(args["env"] == "sandbox")
    }

    @Test func anExpiredPushTokenIsReported() async throws {
        let daemon = try FakeDaemon { conn in
            _ = conn.readLine()
            conn.result(output: ["ok": false, "code": "expired"])
        }
        let registration = PushRegistration(
            token: nil, environment: .sandbox, topic: "com.example.denrei.mac",
            gateway: "https://gateway.example.invalid")
        await #expect(throws: ControlError.expired) {
            try await daemon.client.sendPushToken(registration)
        }
    }

    @Test func aSupersededPushTokenCountsAsTaken() async throws {
        let daemon = try FakeDaemon { conn in
            _ = conn.readLine()
            conn.result(output: ["ok": false, "code": "superseded"])
        }
        let registration = PushRegistration(
            token: nil, environment: .sandbox, topic: "com.example.denrei.mac",
            gateway: "https://gateway.example.invalid")
        let (peer, error) = await daemon.client.attemptPushToken(registration)
        #expect(error == nil)
        #expect(peer != nil)
    }

    @Test func thePushTokenWaitOutlastsItsWindow() async throws {
        #expect(ControlClient.pushTokenTimeout > ControlClient.pushTokenWindow)
        // A daemon that never answers: the app waits past the window, whatever its own
        // timeout, so the request has expired by the time it gives up.
        let daemon = try FakeDaemon { conn in
            _ = conn.readLine()
            usleep(8_000_000)
        }
        var client = daemon.client
        client.timeout = .milliseconds(100)
        let registration = PushRegistration(
            token: nil, environment: .sandbox, topic: "com.example.denrei.mac",
            gateway: "https://gateway.example.invalid")
        let start = ContinuousClock.now
        await #expect(throws: ControlError.timedOut) {
            try await client.sendPushToken(registration)
        }
        let waited = ContinuousClock.now - start
        #expect(waited > ControlClient.pushTokenWindow)
        #expect(waited < ControlClient.pushTokenTimeout + .seconds(1))
    }

    @Test func pushPassesTheUserInfoAsReceived() async throws {
        let requests = Inbox<JSONValue>()
        let daemon = try FakeDaemon { conn in
            if let r = conn.readJSON() { requests.append(r) }
            conn.result()
        }
        let userInfo: [AnyHashable: Any] = [
            "aps": ["content-available": 1],
            "s": "c2VhbGVk",
            "flag": true,
            "ratio": 0.5,
            "list": [1, "two", NSNull()],
        ]
        let payload = try #require(JSONValue(foundation: userInfo))
        try await daemon.client.sendPush(payload)
        let sent = try #require(await requests.next())
        #expect(sent["cmd"] == "push")
        #expect(
            sent["args"]?["payload"]
                == [
                    "aps": ["content-available": 1], "s": "c2VhbGVk", "flag": true,
                    "ratio": 0.5, "list": [1, "two", nil],
                ])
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
                "push": ["state": "bound", "expires_at": 1_800_000_000_000],
            ])
        }
        let status = try await daemon.client.status()
        #expect(status.version == "0.2.0")
        #expect(status.localPath == .up(port: 51234))
        #expect(status.devices == 2)
        #expect(status.pairingOpen == false)
        #expect(status.push == .bound(expires: Date(timeIntervalSince1970: 1_800_000_000)))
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
        #expect(status.push == .unknown)
    }

    @Test func statusShapes() {
        #expect(DaemonStatus(appStatus: ["local": false]).localPath == .down)
        #expect(DaemonStatus(appStatus: ["local": nil]).localPath == .down)
        #expect(DaemonStatus(appStatus: ["local": ["port": 7]]).localPath == .up(port: 7))
        #expect(DaemonStatus(appStatus: [:]).localPath == .unknown)
        #expect(DaemonStatus(appStatus: ["devices": [["id": "a"], ["id": "b", "revoked": true]]]).devices == 1)
        #expect(DaemonStatus(appStatus: ["push": "none"]).push == .none)
        #expect(DaemonStatus(appStatus: ["push": "binding"]).push == .binding)
        #expect(DaemonStatus(appStatus: ["push": ["state": "off", "reason": "local network only"]]).push == .off)
        #expect(DaemonStatus(appStatus: ["push": ["state": "failed", "reason": "gateway down"]]).push
            == .failed(reason: "gateway down"))
        #expect(DaemonStatus(appStatus: ["push": ["state": "bound"]]).push == .bound(expires: nil))
        #expect(DaemonStatus(appStatus: ["pairing": ["open": true]]).pairingOpen == true)
        #expect(DaemonStatus(appStatus: [:]).outdated == [])
        #expect(
            DaemonStatus(appStatus: [
                "outdated": [
                    ["device": "iPad", "too_old": "device"], ["device": "iPhone", "too_old": "mac"],
                    ["device": "Watch", "too_old": "something new"], ["too_old": "mac"],
                ]
            ]).outdated == [.init(device: "iPad", tooOld: .device), .init(device: "iPhone", tooOld: .mac)])
        #expect(DaemonStatus(appStatus: [:]).outdatedPlugins == [])
        #expect(
            DaemonStatus(appStatus: [
                "plugins": [
                    ["agent": "claude", "version": "0.0.9", "seen_at": 1, "outdated": true],
                    ["agent": "codex", "version": "0.1.0", "seen_at": 1, "outdated": false],
                    ["agent": "gemini", "outdated": true], ["outdated": true],
                ]
            ]).outdatedPlugins == [.claude])
        // As the daemon writes it: the local path's port or null, the binding's expiry in
        // Unix seconds.
        let s = DaemonStatus(appStatus: [
            "version": "0.1.0", "local": ["port": 50000], "devices": 1, "pairing": true,
            "push": ["state": "bound", "expires": 1_900_000_000],
        ])
        #expect(s.localPath == .up(port: 50000))
        #expect(s.devices == 1)
        #expect(s.pairingOpen == true)
        #expect(s.push == .bound(expires: Date(timeIntervalSince1970: 1_900_000_000)))
        let off = DaemonStatus(appStatus: [
            "local": nil, "devices": 0, "pairing": false,
            "push": ["state": "failed", "reason": "the push service is not running"],
        ])
        #expect(off.localPath == .down)
        #expect(off.push == .failed(reason: "the push service is not running"))
    }

    @Test func sessionsFromTheCLIStatus() async throws {
        let daemon = try FakeDaemon { conn in
            #expect(conn.readJSON()?["cmd"] == "status")
            conn.result(
                output: [
                    "sessions": [
                        ["id": "s1", "agent": "claude", "cwd": "/work/app", "rc": true, "turn": "idle",
                         "surface": "terminal", "status": "active", "synced": true, "queue": 0, "last_seq": 4],
                        ["id": "s2", "agent": "codex", "cwd": "/work/lib", "label": "fix", "rc": false,
                         "turn": "running"],
                    ]
                ], message: "text")
        }
        let sessions = try await daemon.client.sessions()
        #expect(sessions.map(\.title) == ["app", "fix"])
        #expect(sessions.map(\.rc) == [true, false])
        #expect(sessions.first?.agent == "claude")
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
