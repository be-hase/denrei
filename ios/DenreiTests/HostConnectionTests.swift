import CryptoKit
import DenreiKit
import Foundation
import Synchronization
import Testing
@testable import Denrei

/// What a host shows while it connects, once it is connected and when connecting fails
/// (docs/spec/04-transport.md#choosing-a-path).
@MainActor
struct HostConnectionTests {
    /// A test's stand-in for the paths: each try reports `progress`, then waits for `release`
    /// and throws `error`.
    nonisolated final class FakePaths: Sendable {
        let tries = Mutex(0)
        let release = Mutex<[CheckedContinuation<Void, Never>]>([])

        var count: Int { tries.withLock { $0 } }

        func connect(
            progress report: [InternetProgress], _ progress: @Sendable (InternetProgress) -> Void, error: ConnectionError
        ) async throws(ConnectionError) -> ChannelSession.Connected {
            tries.withLock { $0 += 1 }
            for p in report { progress(p) }
            await withCheckedContinuation { c in release.withLock { $0.append(c) } }
            throw error
        }

        func finish() {
            release.withLock {
                for c in $0 { c.resume() }
                $0.removeAll()
            }
        }

        var waiting: Bool { release.withLock { !$0.isEmpty } }
    }

    @Test func theChannelShowsItsPath() async throws {
        let hosts = FakeHosts()
        let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1"}}"#.utf8)
        let daemon = try await LoopbackDaemon(hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome)
        let connection = hosts.connection
        let endpoint = daemon.endpoint
        connection.connect = { host, keys, hello, _ throws(ConnectionError) in
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, at: endpoint)
        }
        connection.start()
        defer { connection.stop() }
        #expect(await eventually { connection.state == .online })
        #expect(connection.path == .local && connection.note == nil)
        connection.stop()
        #expect(connection.path == nil && connection.state == .offline)
    }

    @Test func anUnansweredAttemptSaysSoAndFails() async throws {
        let hosts = FakeHosts()
        let connection = hosts.connection
        let paths = FakePaths()
        connection.connect = { _, _, _, progress throws(ConnectionError) in
            try await paths.connect(progress: [.offered, .noAnswerYet], progress, error: .noAnswer)
        }
        connection.start()
        defer { connection.stop() }
        #expect(await eventually { connection.note?.contains("didn't answer yet") == true })
        #expect(connection.state == .connecting)
        paths.finish()
        #expect(await eventually {
            if case .failed(let why) = connection.state { why.contains("The Mac didn't answer") } else { false }
        })
        #expect(connection.note == nil && connection.path == nil)
    }

    @Test func anAnswerThatDoesntOpenSuggestsAnotherNetwork() async throws {
        let hosts = FakeHosts()
        let connection = hosts.connection
        let paths = FakePaths()
        connection.connect = { _, _, _, progress throws(ConnectionError) in
            try await paths.connect(progress: [.offered, .answered], progress, error: .noDirectPath("not_connected"))
        }
        connection.start()
        defer { connection.stop() }
        #expect(await eventually { connection.note?.contains("answered") == true })
        paths.finish()
        #expect(await eventually {
            if case .failed(let why) = connection.state { why.contains("Personal Hotspot") } else { false }
        })
    }

    @Test(arguments: [(DenreiError.aborted("no"), true), (.notResumed("no"), false)])
    func onlyARefusedDeviceIsToldToPairAgain(error: DenreiError, refused: Bool) async throws {
        let hosts = FakeHosts()
        let connection = hosts.connection
        connection.connect = { _, _, _, _ throws(ConnectionError) in throw .channel(error) }
        connection.start()
        defer { connection.stop() }
        #expect(await eventually {
            if case .failed(let why) = connection.state { why.contains("pair again") == refused } else { false }
        })
    }

    @Test func aNetworkChangeRetriesAtOnce() async throws {
        let hosts = FakeHosts()
        let connection = hosts.connection
        let paths = FakePaths()
        connection.connect = { _, _, _, progress throws(ConnectionError) in
            try await paths.connect(progress: [.offered], progress, error: .noAnswer)
        }
        connection.start()
        defer { connection.stop() }
        #expect(await eventually { paths.waiting })
        // Under way: only a change of interfaces starts it over.
        connection.networkChanged(interfaces: false)
        #expect(paths.count == 1)
        paths.finish()
        // Waiting for the backoff after an internet attempt (at least 3.75 s): a change of
        // the network tries again now.
        #expect(await eventually { if case .failed = connection.state { true } else { false } })
        connection.networkChanged(interfaces: false)
        #expect(await eventually(.seconds(2)) { paths.count == 2 && paths.waiting })
        connection.networkChanged(interfaces: true)
        #expect(await eventually(.seconds(2)) { paths.count == 3 })
        paths.finish()
    }

    @Test func theBackoffIsLongerAfterAnInternetAttempt() {
        var backoff = HostConnection.Backoff()
        let first = backoff.next(offered: false)
        #expect(first >= .milliseconds(375) && first <= .milliseconds(625))
        let internet = backoff.next(offered: true)
        #expect(internet >= .milliseconds(3750) && internet <= .milliseconds(6250))
        for _ in 0..<10 { _ = backoff.next(offered: true) }
        #expect(backoff.next(offered: true) <= .seconds(75))
        #expect(backoff.next(offered: false) <= .milliseconds(1250))
    }

    @Test func aHostWithOnlyAGrantIsReachedOverTheInternet() async throws {
        let hosts = FakeHosts()
        var host = PairedHost(key: hosts.hostKey.publicKey, name: "mac", boxKey: hosts.hostBox.publicKey,
                              discoveryKey: nil, enrollment: 1_765_600_000_000)
        let given = host.update(grant: try hosts.grant(), device: hosts.device.signing.publicKey)
        #expect(given)
        // Nothing to look for on the local network, and no internet path in this build.
        let local = HostConnection(host: host, keys: hosts.device.deviceKeys)
        local.start()
        #expect(await eventually { if case .failed(let why) = local.state { why.contains("Pair this Mac again") } else { false } })
        local.stop()
        // With one, it tries.
        let connection = HostConnection(host: host, keys: hosts.device.deviceKeys)
        connection.internet = InternetPath(send: { _, _, _ throws(RelayError) in nil })
        let paths = FakePaths()
        connection.connect = { _, _, _, progress throws(ConnectionError) in
            try await paths.connect(progress: [.offered], progress, error: .noAnswer)
        }
        connection.start()
        defer { connection.stop() }
        #expect(await eventually { paths.waiting && connection.state == .connecting })
        paths.finish()
    }
}
