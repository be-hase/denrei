import Darwin
import Foundation
import Synchronization
import Testing

@testable import RCAControl

/// Waits until `condition` holds, up to `timeout`.
func eventually(timeout: Duration = .seconds(5), _ condition: () async -> Bool) async -> Bool {
    let deadline = ContinuousClock.now + timeout
    while ContinuousClock.now < deadline {
        if await condition() { return true }
        try? await Task.sleep(for: .milliseconds(10))
    }
    return await condition()
}

@Suite(.timeLimit(.minutes(1))) struct ProcessIdentityTests {
    func sleeper(ignoringTerm: Bool = false) throws -> Process {
        let p = Process()
        p.executableURL = URL(filePath: "/bin/sh")
        // `exec` keeps the ignored SIGTERM, and leaves no shell behind.
        p.arguments = ["-c", (ignoringTerm ? "trap '' TERM; " : "") + "exec /bin/sleep 30"]
        try p.run()
        return p
    }

    @Test func identifiesAProcessByPIDAndStartTime() throws {
        let p = try sleeper()
        defer { p.terminate() }
        usleep(100_000)  // until the shell has exec'd sleep
        let id = try #require(ProcessIdentity.of(p.processIdentifier))
        #expect(id.isRunning)
        #expect(ProcessIdentity.of(p.processIdentifier) == id)
        #expect(id.parent == getpid())
        let started = Date(timeIntervalSince1970: Double(id.started) / 1e6)
        #expect(abs(started.timeIntervalSinceNow) < 30)
        #expect(id.executable?.lastPathComponent == "sleep")
    }

    @Test func anotherStartTimeIsAnotherProcess() throws {
        let p = try sleeper()
        defer { p.terminate() }
        let id = try #require(ProcessIdentity.of(p.processIdentifier))
        // Same PID, different start: as if the PID had been reused.
        let other = ProcessIdentity(pid: id.pid, started: id.started - 1)
        #expect(!other.isRunning)
        #expect(other.parent == nil)
        #expect(!other.send(SIGTERM))
        usleep(100_000)
        #expect(p.isRunning)
    }

    @Test func endedProcessesAreGone() async throws {
        let p = try sleeper()
        let id = try #require(ProcessIdentity.of(p.processIdentifier))
        await id.terminate(grace: .seconds(2))
        p.waitUntilExit()
        #expect(!id.isRunning)
        #expect(!id.send(SIGKILL))
        #expect(ProcessIdentity.of(-1) == nil)
    }

    @Test func aProcessIgnoringSIGTERMIsKilledAfterTheGrace() async throws {
        let p = try sleeper(ignoringTerm: true)
        let id = try #require(ProcessIdentity.of(p.processIdentifier))
        usleep(100_000)  // until the trap is set
        let start = ContinuousClock.now
        await id.terminate(grace: .milliseconds(300))
        p.waitUntilExit()
        #expect(ContinuousClock.now - start >= .milliseconds(300))
        #expect(p.terminationReason == .uncaughtSignal)
        #expect(p.terminationStatus == SIGKILL)
    }
}

@Suite struct ToolLinkTests {
    func scratch() throws -> URL {
        let dir = URL(filePath: NSTemporaryDirectory() + "rcal-\(UUID().uuidString.prefix(8))")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    func destination(_ link: URL) -> String? {
        try? FileManager.default.destinationOfSymbolicLink(atPath: link.path)
    }

    @Test func createsTheLinkAndItsFolder() throws {
        let dir = try scratch()
        defer { try? FileManager.default.removeItem(at: dir) }
        let link = dir.appending(path: "bin/rca")
        try ToolLink.install(target: URL(filePath: "/app/Contents/Helpers/rca"), at: link)
        #expect(destination(link) == "/app/Contents/Helpers/rca")
    }

    @Test func replacesALinkEvenADanglingOne() throws {
        let dir = try scratch()
        defer { try? FileManager.default.removeItem(at: dir) }
        let link = dir.appending(path: "rca")
        try FileManager.default.createSymbolicLink(atPath: link.path, withDestinationPath: "/nowhere/rca")
        try ToolLink.install(target: URL(filePath: "/new/rca"), at: link)
        #expect(destination(link) == "/new/rca")
        // Nothing left beside it.
        #expect(try FileManager.default.contentsOfDirectory(atPath: dir.path) == ["rca"])
        // Installing the same again changes nothing.
        try ToolLink.install(target: URL(filePath: "/new/rca"), at: link)
        #expect(destination(link) == "/new/rca")
    }

    @Test func refusesAFileAndLeavesIt() throws {
        let dir = try scratch()
        defer { try? FileManager.default.removeItem(at: dir) }
        let link = dir.appending(path: "rca")
        try Data("#!/bin/sh\n".utf8).write(to: link)
        #expect(throws: ToolLink.Failure.occupied(kind: "file")) {
            try ToolLink.install(target: URL(filePath: "/new/rca"), at: link)
        }
        #expect(try Data(contentsOf: link) == Data("#!/bin/sh\n".utf8))
    }

    @Test func refusesAFolderAndLeavesItsContents() throws {
        let dir = try scratch()
        defer { try? FileManager.default.removeItem(at: dir) }
        let link = dir.appending(path: "rca")
        try FileManager.default.createDirectory(at: link, withIntermediateDirectories: true)
        try Data("keep".utf8).write(to: link.appending(path: "important"))
        #expect(throws: ToolLink.Failure.occupied(kind: "folder")) {
            try ToolLink.install(target: URL(filePath: "/new/rca"), at: link)
        }
        #expect(try Data(contentsOf: link.appending(path: "important")) == Data("keep".utf8))
    }
}

/// What the relay sent, and how the fake daemon answers.
actor FakeDaemonCalls {
    var sent: [String] = []
    /// Answers for the next requests, used up in order; then success.
    var answers: [ControlError?] = []
    var tokenDelay: Duration = .zero
    /// The daemon process that answers now.
    var peer = ProcessIdentity(pid: 100, started: 1)
    /// Daemon processes that answer the next token requests, used up in order; `nil` for
    /// one the app can't identify.
    var peerPlan: [pid_t?] = []
    /// What the fake daemon keeps, as the real one does: the token it applied last and its
    /// `seq`, refusing one that isn't higher.
    var current: String?
    var applied: Int64 = 0
    /// The `seq` of every token request, in order.
    var seqs: [Int64] = []
    /// Requests that timed out on the app's side, which the daemon gets to later.
    var held: [(what: String, seq: Int64)] = []

    func record(_ what: String) throws(ControlError) {
        sent.append(what)
        if !answers.isEmpty, let error = answers.removeFirst() { throw error }
    }

    /// A token request, answered by the next planned daemon if there is one.
    func token(_ what: String, seq: Int64) -> (peer: ProcessIdentity?, error: ControlError?) {
        var answering: ProcessIdentity? = peer
        if !peerPlan.isEmpty {
            if let pid = peerPlan.removeFirst() {
                peer = ProcessIdentity(pid: pid, started: 1)
                answering = peer
            } else {
                answering = nil
            }
        }
        seqs.append(seq)
        sent.append(what)
        if !answers.isEmpty, let error = answers.removeFirst() {
            if error == .timedOut { held.append((what, seq)) }
            return (answering, error)
        }
        guard apply(what, seq) else { return (answering, .stale(applied: applied)) }
        return (answering, nil)
    }

    private func apply(_ what: String, _ seq: Int64) -> Bool {
        guard seq > applied else { return false }
        applied = seq
        current = what
        return true
    }

    /// The held requests reach the daemon now.
    func deliverHeld() {
        for h in held { _ = apply(h.what, h.seq) }
        held = []
    }

    func preset(applied: Int64) { self.applied = applied }

    func plan(peers: [pid_t?]) { peerPlan = peers }

    /// A push meant for `expected`: another daemon gets nothing.
    func push(_ n: Int64, to expected: ProcessIdentity) throws(ControlError) {
        guard expected == peer else {
            sent.append("refused:\(n)")
            throw .daemonChanged
        }
        try record("push:\(n)")
    }

    func replace(peer: pid_t) { self.peer = ProcessIdentity(pid: peer, started: 1) }

    func answer(_ a: [ControlError?]) { answers = a }
    func delayTokens(_ d: Duration) { tokenDelay = d }
    func delay() -> Duration { tokenDelay }
}

@Suite(.timeLimit(.minutes(1))) struct PushRelayTests {
    static func registration(_ byte: UInt8?) -> PushRegistration {
        PushRegistration(
            token: byte.map { Data([$0]) }, environment: .sandbox, topic: "com.example.rca.mac",
            gateway: "https://gateway.example.invalid")
    }

    static func relay(
        _ calls: FakeDaemonCalls,
        limits: PushRelay.Limits = .init(retryDelay: .milliseconds(20), refusedTokenDelay: .milliseconds(60)),
        notes: Notes = Notes()
    ) -> PushRelay {
        let seqs = SeqCounter()
        return PushRelay(
            limits: limits,
            sendToken: { r, seq in
                let d = await calls.delay()
                if d > .zero { try? await Task.sleep(for: d) }
                return await calls.token("token:" + (r.token.map(PushRegistration.hex) ?? "none"), seq: seq)
            },
            sendPush: { p, peer throws(ControlError) in
                try await calls.push(p["n"]?.intValue ?? -1, to: peer)
            },
            nextSeq: { seqs.next() },
            note: { notes.add($0) })
    }

    /// The app's `seq`, without the clock: 1, 2, 3, ... unless a floor lifts it.
    final class SeqCounter: Sendable {
        private let last = Mutex<Int64>(0)
        func next() -> Int64? {
            last.withLock {
                let next = PushSequence.next(last: $0, now: Date(timeIntervalSince1970: 0))
                if let next { $0 = next }
                return next
            }
        }
    }

    final class Notes: Sendable {
        private let list = Mutex<[String]>([])
        func add(_ s: String) { list.withLock { $0.append(s) } }
        var all: [String] { list.withLock { $0 } }
    }

    @Test func pushesWaitForTheDaemonAndFollowTheToken() async {
        let calls = FakeDaemonCalls()
        let relay = Self.relay(calls)
        await relay.setToken(Self.registration(0xAB))
        for n in 1...3 { await relay.received(["n": .int(Int64(n))]) }
        try? await Task.sleep(for: .milliseconds(50))
        #expect(await calls.sent.isEmpty)
        await relay.daemonReady()
        #expect(await eventually { await calls.sent.count == 4 })
        #expect(await calls.sent == ["token:ab", "push:1", "push:2", "push:3"])
    }

    @Test func aRestartedDaemonHearsTheTokenBeforeWaitingPushes() async {
        let calls = FakeDaemonCalls()
        let relay = Self.relay(calls)
        await relay.setToken(Self.registration(1))
        await relay.daemonReady()
        #expect(await eventually { await calls.sent == ["token:01"] })
        await relay.daemonLost()
        await relay.received(["n": 7])
        try? await Task.sleep(for: .milliseconds(50))
        await relay.daemonReady()
        #expect(await eventually { await calls.sent.count == 3 })
        #expect(await calls.sent == ["token:01", "token:01", "push:7"])
    }

    @Test func aNewerTokenIsNeverFollowedByAnOlderOne() async {
        let calls = FakeDaemonCalls()
        await calls.delayTokens(.milliseconds(150))
        let relay = Self.relay(calls)
        await relay.daemonReady()
        await relay.setToken(Self.registration(1))
        try? await Task.sleep(for: .milliseconds(30))
        // While the first is on its way: two more, only the latest goes.
        await relay.setToken(Self.registration(2))
        await relay.setToken(Self.registration(3))
        #expect(await eventually { await calls.sent.count == 2 })
        try? await Task.sleep(for: .milliseconds(300))
        #expect(await calls.sent == ["token:01", "token:03"])
    }

    @Test func aFailedTokenIsRetriedButNotOverAnewerOne() async {
        let calls = FakeDaemonCalls()
        await calls.answer([.notRunning, .notRunning])
        let relay = Self.relay(calls)
        await relay.daemonReady()
        await relay.setToken(Self.registration(1))
        await relay.received(["n": 1])
        #expect(await eventually { await calls.sent.count == 4 })
        #expect(await calls.sent == ["token:01", "token:01", "token:01", "push:1"])
    }

    @Test func pushesStayInOrderAcrossFailures() async {
        let calls = FakeDaemonCalls()
        let relay = Self.relay(calls)
        await relay.setToken(Self.registration(nil))
        await relay.daemonReady()
        #expect(await eventually { await calls.sent == ["token:none"] })
        await calls.answer([.closed, .timedOut])
        for n in 1...3 { await relay.received(["n": .int(Int64(n))]) }
        #expect(await eventually { await calls.sent.count == 6 })
        #expect(await calls.sent == ["token:none", "push:1", "push:1", "push:1", "push:2", "push:3"])
        #expect(await relay.waiting == 0)
    }

    @Test func theQueueIsBoundedInCountAndAge() async {
        let calls = FakeDaemonCalls()
        let notes = Notes()
        let relay = Self.relay(
            calls, limits: .init(maxPushes: 3, maxAge: .milliseconds(200), retryDelay: .milliseconds(20)),
            notes: notes)
        for n in 1...5 { await relay.received(["n": .int(Int64(n))]) }
        #expect(await relay.waiting == 3)
        #expect(notes.all.count == 2)
        try? await Task.sleep(for: .milliseconds(300))
        await relay.received(["n": 6])
        #expect(await relay.waiting == 1)
        await relay.setToken(Self.registration(nil))
        await relay.daemonReady()
        #expect(await eventually { await calls.sent == ["token:none", "push:6"] })
        #expect(notes.all.contains { $0.contains("waited too long") })
    }

    @Test func aDaemonWithoutTheAppRequestsGetsNoPushes() async {
        let calls = FakeDaemonCalls()
        await calls.answer([.unsupported("push_token")])
        let notes = Notes()
        let relay = Self.relay(calls, notes: notes)
        await relay.setToken(Self.registration(1))
        await relay.received(["n": 1])
        await relay.daemonReady()
        #expect(await eventually { await relay.waiting == 0 })
        #expect(await calls.sent == ["token:01"])
        #expect(notes.all.contains { $0.contains("doesn't take them") })
    }

    @Test func aDaemonThatEndsMidRequestKeepsThePush() async {
        let calls = FakeDaemonCalls()
        let relay = Self.relay(calls)
        await relay.setToken(Self.registration(1))
        await relay.daemonReady()
        #expect(await eventually { await calls.sent == ["token:01"] })
        await calls.answer([.closed])
        await relay.received(["n": 1])
        #expect(await eventually { await calls.sent.count == 3 })
        #expect(await calls.sent == ["token:01", "push:1", "push:1"])
    }

    @Test func pushesWaitForTheRegistration() async {
        let calls = FakeDaemonCalls()
        let relay = Self.relay(calls)
        await relay.daemonReady()
        await relay.received(["n": 1])
        try? await Task.sleep(for: .milliseconds(80))
        #expect(await calls.sent.isEmpty)
        await relay.setToken(Self.registration(nil))
        #expect(await eventually { await calls.sent == ["token:none", "push:1"] })
    }

    @Test func aReplacedDaemonHearsTheTokenBeforeTheNextPush() async {
        let calls = FakeDaemonCalls()
        let relay = Self.relay(calls)
        await relay.setToken(Self.registration(1))
        await relay.daemonReady()
        #expect(await eventually { await calls.sent == ["token:01"] })
        // Another daemon took over before the supervisor noticed.
        await calls.replace(peer: 200)
        await relay.received(["n": 1])
        #expect(await eventually { await calls.sent.count == 4 })
        #expect(await calls.sent == ["token:01", "refused:1", "token:01", "push:1"])
    }

    @Test func aBusyDaemonGetsThePushAgain() async {
        let calls = FakeDaemonCalls()
        let relay = Self.relay(calls)
        await relay.setToken(Self.registration(1))
        await relay.daemonReady()
        #expect(await eventually { await calls.sent == ["token:01"] })
        await calls.answer([.failed("busy"), .failed("busy")])
        for n in 1...2 { await relay.received(["n": .int(Int64(n))]) }
        #expect(await eventually { await calls.sent.count == 5 })
        #expect(await calls.sent == ["token:01", "push:1", "push:1", "push:1", "push:2"])
        #expect(await relay.waiting == 0)
    }

    @Test func aTokenRequestCutShortIsSentAgain() async {
        let calls = FakeDaemonCalls()
        await calls.answer([.closed])
        let relay = Self.relay(calls)
        await relay.setToken(Self.registration(1))
        await relay.received(["n": 1])
        await relay.daemonReady()
        #expect(await eventually { await calls.sent.count == 3 })
        #expect(await calls.sent == ["token:01", "token:01", "push:1"])
    }

    @Test func aDaemonThatDropsEveryTokenRequestIsTreatedAsOlder() async {
        let calls = FakeDaemonCalls()
        await calls.answer([.closed, .closed, .closed])
        let notes = Notes()
        let relay = Self.relay(calls, notes: notes)
        await relay.setToken(Self.registration(1))
        await relay.received(["n": 1])
        await relay.daemonReady()
        #expect(await eventually { await relay.waiting == 0 })
        #expect(await calls.sent == ["token:01", "token:01", "token:01"])
    }

    @Test func aRefusedTokenHoldsThePushesAndIsSentAgain() async {
        let calls = FakeDaemonCalls()
        await calls.answer([.failed("bad gateway")])
        let relay = Self.relay(calls)
        await relay.setToken(Self.registration(1))
        await relay.received(["n": 1])
        await relay.daemonReady()
        #expect(await eventually { await calls.sent == ["token:01"] })
        try? await Task.sleep(for: .milliseconds(20))
        #expect(await calls.sent == ["token:01"])
        #expect(await eventually { await calls.sent == ["token:01", "token:01", "push:1"] })
    }

    @Test func closedConnectionsCountPerDaemonProcess() async {
        let calls = FakeDaemonCalls()
        // Three closed connections, each from another daemon process: none is older.
        await calls.answer([.closed, .closed, .closed])
        await calls.plan(peers: [100, 200, 300])
        let relay = Self.relay(calls)
        await relay.setToken(Self.registration(1))
        await calls.replace(peer: 300)
        await relay.received(["n": 1])
        await relay.daemonReady()
        #expect(await eventually { await calls.sent.count == 5 })
        #expect(await calls.sent == Array(repeating: "token:01", count: 4) + ["push:1"])
    }

    @Test func aLateOlderRequestNeverReplacesANewerToken() async {
        let calls = FakeDaemonCalls()
        await calls.delayTokens(.milliseconds(60))
        await calls.answer([.timedOut])
        let relay = Self.relay(calls)
        await relay.daemonReady()
        // A times out (the daemon has it, unanswered); B and C are taken.
        await relay.setToken(Self.registration(0xA))
        try? await Task.sleep(for: .milliseconds(20))
        await relay.setToken(Self.registration(0xB))
        #expect(await eventually { await calls.current == "token:0b" })
        await relay.setToken(Self.registration(0xC))
        #expect(await eventually { await calls.current == "token:0c" })
        // Then A reaches the daemon: its seq is lower, so it changes nothing.
        await calls.deliverHeld()
        #expect(await calls.current == "token:0c")
        #expect(await calls.sent == ["token:0a", "token:0b", "token:0c"])
        let seqs = await calls.seqs
        #expect(seqs == seqs.sorted() && Set(seqs).count == seqs.count)
    }

    @Test func onlyClosedConnectionsInARowMeanAnOlderDaemon() async {
        let calls = FakeDaemonCalls()
        // A timeout between them starts the count again.
        await calls.answer([.closed, .closed, .timedOut, .closed, .closed])
        let relay = Self.relay(calls)
        await relay.setToken(Self.registration(1))
        await relay.received(["n": 1])
        await relay.daemonReady()
        #expect(await eventually { await calls.sent.count == 7 })
        #expect(await calls.sent == Array(repeating: "token:01", count: 6) + ["push:1"])
    }

    @Test func aRefusedLatestTokenContinuesAboveTheDaemonsSeq() async {
        let calls = FakeDaemonCalls()
        // Another copy of the app numbered its requests up to 1000.
        await calls.preset(applied: 1000)
        let relay = Self.relay(calls)
        await relay.setToken(Self.registration(1))
        await relay.received(["n": 1])
        await relay.daemonReady()
        #expect(await eventually { await calls.sent.count == 3 })
        #expect(await calls.sent == ["token:01", "token:01", "push:1"])
        #expect(await calls.seqs == [1, 1001])
        #expect(await calls.current == "token:01")
    }

    @Test func aTokenTakenByAnUnidentifiedProcessIsSentAgain() async {
        let calls = FakeDaemonCalls()
        await calls.plan(peers: [nil])
        let relay = Self.relay(calls)
        await relay.setToken(Self.registration(1))
        await relay.received(["n": 1])
        await relay.daemonReady()
        #expect(await eventually { await calls.sent.count == 3 })
        // No push to a process nobody knows: the token goes again first.
        #expect(await calls.sent == ["token:01", "token:01", "push:1"])
    }

    @Test func theSequenceKeepsGrowing() {
        let now = Date(timeIntervalSince1970: 1_800_000_000)
        #expect(PushSequence.next(last: 0, now: now) == 1_800_000_000_000)
        // A clock set back doesn't take it lower.
        #expect(PushSequence.next(last: 1_800_000_000_000, now: Date(timeIntervalSince1970: 1)) == 1_800_000_000_001)
        #expect(PushSequence.next(last: 5, above: 1_900_000_000_000, now: now) == 1_900_000_000_001)
        #expect(PushSequence.next(last: 0, now: Date(timeIntervalSince1970: -5)) == 1)
    }

    @Test func theSequenceStopsAtTheTopInsteadOfTrapping() {
        // A clock far past the range saturates.
        #expect(PushSequence.next(last: 0, now: Date(timeIntervalSince1970: 1e17)) == .max)
        #expect(PushSequence.next(last: .max - 1, now: Date(timeIntervalSince1970: 0)) == .max)
        #expect(PushSequence.next(last: .max) == nil)
        #expect(PushSequence.next(last: 0, above: .max) == nil)
    }

    @Test func aDaemonAtTheTopSeqGetsOneTryNotALoop() async {
        let calls = FakeDaemonCalls()
        await calls.preset(applied: .max)
        let notes = Notes()
        let relay = Self.relay(calls, notes: notes)
        await relay.setToken(Self.registration(1))
        await relay.daemonReady()
        #expect(await eventually { notes.all.contains { $0.contains("no push_token seq is left") } })
        try? await Task.sleep(for: .milliseconds(100))
        #expect(await calls.sent == ["token:01"])
    }

    @Test func aDaemonsFloorDoesntFollowTheAppToAnotherDaemon() async {
        let calls = FakeDaemonCalls()
        // Daemon A has applied the highest seq there is: nothing can go to it.
        await calls.preset(applied: .max)
        let notes = Notes()
        let relay = Self.relay(calls, notes: notes)
        await relay.setToken(Self.registration(1))
        await relay.received(["n": 1])
        await relay.daemonReady()
        #expect(await eventually { notes.all.contains { $0.contains("no push_token seq is left") } })
        #expect(await calls.sent == ["token:01"])
        // Daemon B, with fresh state, takes the registration from the app's own sequence.
        await calls.replace(peer: 200)
        await calls.preset(applied: 0)
        await relay.daemonLost()
        await relay.daemonReady()
        #expect(await eventually { await calls.sent.count == 3 })
        #expect(await calls.sent == ["token:01", "token:01", "push:1"])
        #expect(await calls.seqs == [1, 2])
        #expect(await calls.current == "token:01")
    }

    @Test func aFloorFromOneDaemonIsDroppedWhenAnotherAnswers() async {
        let calls = FakeDaemonCalls()
        await calls.preset(applied: 1000)
        // A refuses (applied 1000) and then goes; B answers the next request without the
        // supervisor noticing, and times out; its reply drops A's floor.
        await calls.answer([nil, .timedOut, nil])
        await calls.plan(peers: [100, 200, 200])
        let relay = Self.relay(calls)
        await relay.setToken(Self.registration(1))
        await relay.daemonReady()
        #expect(await eventually { await calls.seqs.count >= 3 })
        // 1 (refused by A), 1001 (lifted for A, but it reached B), then the app's own
        // sequence again, as B answered.
        #expect(await calls.seqs.prefix(3) == [1, 1001, 3])
    }

    @Test func aClosureByAnUnidentifiedProcessEndsTheStreak() async {
        let calls = FakeDaemonCalls()
        await calls.answer([.closed, .closed, .closed, .closed])
        // Without the unidentified one in the middle, 100 would close three in a row.
        await calls.plan(peers: [100, nil, 100, 100])
        let relay = Self.relay(calls)
        await relay.setToken(Self.registration(1))
        await calls.replace(peer: 100)
        await relay.received(["n": 1])
        await relay.daemonReady()
        #expect(await eventually { await calls.sent.count == 6 })
        #expect(await calls.sent == Array(repeating: "token:01", count: 5) + ["push:1"])
    }

    @Test func theSameRegistrationIsSentOnce() async {
        let calls = FakeDaemonCalls()
        let relay = Self.relay(calls)
        await relay.daemonReady()
        await relay.setToken(Self.registration(1))
        #expect(await eventually { await calls.sent == ["token:01"] })
        await relay.setToken(Self.registration(1))
        try? await Task.sleep(for: .milliseconds(80))
        #expect(await calls.sent == ["token:01"])
    }
}

@Suite(.timeLimit(.minutes(1))) struct LineLimitTests {
    @Test func aLongLineIsRefusedWhereverItsNewlineFalls() async throws {
        let daemon = try FakeDaemon { conn in
            _ = conn.readLine()
            // Over the limit, newline included in the same write.
            conn.write(String(repeating: "x", count: ControlConnection.maxLine + 10) + "\n")
        }
        await #expect(throws: ControlError.badReply("a reply line is too long")) {
            _ = try await daemon.client.ping()
        }
    }
}
