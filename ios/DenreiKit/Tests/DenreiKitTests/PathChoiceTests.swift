import Foundation
import Synchronization
import Testing

@testable import DenreiKit

/// Choosing a path, with both paths played by the test.
@Suite(.timeLimit(.minutes(1))) struct PathChoiceTests {
    /// A path the test finishes when it wants.
    final class Path: Sendable {
        let started = Inbox<Void>()
        let startedFlag = Mutex(false)
        let result = Inbox<Result<String, ConnectionError>>()
        let cancelled = Mutex(false)
        let discarded = Mutex<[String]>([])

        func run() async throws(ConnectionError) -> String {
            startedFlag.withLock { $0 = true }
            started.append(())
            do {
                return try await result.next().get()
            } catch {
                if Task.isCancelled { cancelled.withLock { $0 = true } }
                throw error
            }
        }

        var hasStarted: Bool { startedFlag.withLock { $0 } }
    }

    final class Box<T: Sendable>: Sendable {
        let value: Mutex<T?> = Mutex(nil)
    }

    func race(
        internetAfter: Duration = .milliseconds(200), internet: Path?, discard: Box<String> = Box(),
        local: @escaping @Sendable (PathChoice.LocalSearch) async throws(ConnectionError) -> String
    ) -> Task<(String, Bool), any Error> {
        Task {
            var internetRun: (@Sendable () async throws(ConnectionError) -> String)?
            if let internet {
                internetRun = { @Sendable () throws(ConnectionError) -> String in try await internet.run() }
            }
            return try await PathChoice.first(
                internetAfter: internetAfter, local: local, internet: internetRun,
                discard: { v in discard.value.withLock { $0 = v } })
        }
    }

    @Test func browsingGoesOnWhileTheInternetPathTries() async throws {
        let (local, internet) = (Path(), Path())
        let searching = Box<PathChoice.LocalSearch>()
        let task = race(internet: internet) { search throws(ConnectionError) in
            searching.value.withLock { $0 = search }
            return try await local.run()
        }
        try await internet.started.next()
        let search = try #require(searching.value.withLock { $0 })
        #expect(search.internetTrying)
        // A window that has run out stays open while it is held.
        let window = BrowseWindow(timeout: .milliseconds(1), held: { search.internetTrying })
        try await Task.sleep(for: .milliseconds(20))
        #expect(window.current.ends > .now)
        internet.result.append(.failure(.noAnswer))
        while search.internetTrying { try await Task.sleep(for: .milliseconds(5)) }
        #expect(window.current.ends < .now)
        local.result.append(.success("local"))
        #expect(try await task.value.0 == "local")
    }

    @Test func aLocalCandidateFoundInTimeKeepsTheInternetPathOff() async throws {
        let (local, internet) = (Path(), Path())
        let task = race(internet: internet) { search throws(ConnectionError) in
            search.found()
            return try await local.run()
        }
        try await local.started.next()
        try await Task.sleep(for: .milliseconds(400))
        #expect(!internet.hasStarted)
        local.result.append(.success("local"))
        let (value, isLocal) = try await task.value
        #expect(value == "local" && isLocal)
        #expect(!internet.hasStarted)
    }

    @Test func withoutALocalCandidateTheInternetPathStartsAndCanWin() async throws {
        let (local, internet) = (Path(), Path())
        let start = ContinuousClock.now
        let task = race(internet: internet) { _ throws(ConnectionError) in try await local.run() }
        try await internet.started.next()
        #expect(ContinuousClock.now - start >= .milliseconds(200))
        internet.result.append(.success("internet"))
        let (value, isLocal) = try await task.value
        #expect(value == "internet" && !isLocal)
        // The local search is cancelled.
        while !local.cancelled.withLock({ $0 }) { try await Task.sleep(for: .milliseconds(5)) }
    }

    @Test func bothStayEligibleAndTheFirstToFinishWins() async throws {
        let (local, internet) = (Path(), Path())
        let task = race(internet: internet) { search throws(ConnectionError) in
            // Found only after the internet path has started.
            try? await Task.sleep(for: .milliseconds(300))
            search.found()
            return try await local.run()
        }
        try await internet.started.next()
        try await local.started.next()
        local.result.append(.success("local"))
        let (value, isLocal) = try await task.value
        #expect(value == "local" && isLocal)
        while !internet.cancelled.withLock({ $0 }) { try await Task.sleep(for: .milliseconds(5)) }
    }

    @Test func aFailedLocalCandidateStartsTheInternetPathAtOnce() async throws {
        let internet = Path()
        let start = ContinuousClock.now
        let task = race(internetAfter: .seconds(30), internet: internet) { search throws(ConnectionError) in
            search.found()
            search.failed()
            try? await Task.sleep(for: .seconds(30))
            throw .notFound
        }
        try await internet.started.next()
        #expect(ContinuousClock.now - start < .seconds(5))
        internet.result.append(.success("internet"))
        #expect(try await task.value.0 == "internet")
    }

    @Test func aResultThatComesSecondIsDiscarded() async throws {
        let discarded = Box<String>()
        let internet = Path()
        let never = Inbox<Void>()
        let task = race(internetAfter: .milliseconds(10), internet: internet, discard: discarded) { _ throws(ConnectionError) in
            // Finishes once cancelled, as a handshake that was about done might.
            try? await never.next()
            return "local"
        }
        try await internet.started.next()
        internet.result.append(.success("internet"))
        #expect(try await task.value.0 == "internet")
        while discarded.value.withLock({ $0 }) == nil { try await Task.sleep(for: .milliseconds(5)) }
        #expect(discarded.value.withLock { $0 } == "local")
    }

    /// The Mac's word that one side is too old ends the race: the other path's failure, which
    /// would otherwise be the more telling one, doesn't hide it.
    @Test func anOutdatedSideSettlesIt() async throws {
        let internet = Path()
        let task = race(internetAfter: .seconds(30), internet: internet) { search throws(ConnectionError) in
            search.found()
            search.failed()
            throw .outdated(.mac(name: "mac"))
        }
        await #expect(throws: ConnectionError.outdated(.mac(name: "mac"))) { try await task.value }
        // An abort that says so is cleartext: it settles nothing.
        #expect(!ConnectionError.channel(.aborted("handshake version 2 is newer than this Mac's denrei; update denrei for Mac")).settles)
        #expect(ConnectionError.outdated(.app).settles)
    }

    @Test func whenBothFailTheMoreTellingFailureIsThrown() async throws {
        let internet = Path()
        let task = race(internet: internet) { _ throws(ConnectionError) in throw .notFound }
        try await internet.started.next()
        internet.result.append(.failure(.noDirectPath("no pair answered")))
        await #expect(throws: ConnectionError.noDirectPath("no pair answered")) { try await task.value }

        // Without an internet path, the local failure.
        let alone = race(internet: nil) { _ throws(ConnectionError) in throw .notFound }
        await #expect(throws: ConnectionError.notFound) { try await alone.value }

        #expect(PathChoice.best(local: .notFound, internet: .noAnswer) == .noAnswer)
        #expect(PathChoice.best(local: .timeout("x"), internet: .noAnswer) == .noAnswer)
        #expect(PathChoice.best(local: .network("local network access is off"), internet: .noAnswer)
            == .network("local network access is off"))
        #expect(PathChoice.best(local: .network("off"), internet: .noDirectPath("d")) == .noDirectPath("d"))
        #expect(PathChoice.best(local: nil, internet: nil) == .notFound)
    }

    @Test func cancellingEndsBothPaths() async throws {
        let (local, internet) = (Path(), Path())
        let task = race(internetAfter: .milliseconds(10), internet: internet) { _ throws(ConnectionError) in
            try await local.run()
        }
        try await internet.started.next()
        try await local.started.next()
        task.cancel()
        await #expect(throws: ConnectionError.closed) { try await task.value }
        while !local.cancelled.withLock({ $0 }) || !internet.cancelled.withLock({ $0 }) {
            try await Task.sleep(for: .milliseconds(5))
        }
    }
}
