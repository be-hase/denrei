import Foundation
import Synchronization

/// How much of a Mac is in use, as its page shows it (`Question::Usage` in the core).
struct MacUsage: Decodable {
    struct Memory: Decodable {
        let percent: Int
        /// "10.9 / 16 GB".
        let of: String
    }

    struct Disk: Decodable {
        let percent: Int
        /// "95 GB".
        let free: String
        let room: Room
    }

    struct Battery: Decodable {
        /// What the Mac runs on.
        enum Power: String, Decodable { case charging, battery, pluggedIn = "plugged_in" }

        let percent: Int
        let power: Power
        let room: Room
    }

    /// How much is left, on the disk or in the battery.
    enum Room: String, Decodable { case enough, low, veryLow = "very_low" }

    /// Nil in the first answer after a while.
    let cpu: Int?
    let memory: Memory
    let disk: Disk?
    /// Nil on a Mac without one.
    let battery: Battery?
    /// After how many milliseconds to ask again.
    let again: Int
}

/// What a Mac said of its use while its page was open.
struct UsageHistory {
    struct Point: Equatable {
        let at: Date
        let percent: Int
    }

    /// How far back the graphs go.
    static let span: TimeInterval = 120
    /// After this long without an answer, nothing is shown until the next, and the graphs start over.
    private static let gap: TimeInterval = 10

    private(set) var latest: MacUsage?
    private(set) var cpu: [Point] = []
    private(set) var memory: [Point] = []

    /// It no longer says how much is in use.
    func isOld(at now: Date = .now) -> Bool {
        memory.last.map { now.timeIntervalSince($0.at) > Self.gap } ?? false
    }

    mutating func take(_ usage: MacUsage, at now: Date = .now) {
        if isOld(at: now) { self = UsageHistory() }
        if let percent = usage.cpu { cpu.append(Point(at: now, percent: percent)) }
        memory.append(Point(at: now, percent: usage.memory.percent))
        // One point before the start stays, for the line to reach the edge.
        for line in [\Self.cpu, \Self.memory] {
            while self[keyPath: line].count > 1, now.timeIntervalSince(self[keyPath: line][1].at) >= Self.span { self[keyPath: line].removeFirst() }
        }
        latest = usage
    }
}

extension HostConnection {
    /// Asks the Mac how much of it is in use, again and again until the task is cancelled. A Mac
    /// that doesn't know the question isn't asked again.
    func followUsage() async {
        let page = OpenPage()
        // While an answer is waited for, too.
        let watch = Task {
            while page.open, !Task.isCancelled {
                if usage.isOld() { usage = UsageHistory() }
                try? await Task.sleep(for: .seconds(1))
            }
        }
        defer { watch.cancel() }
        await withTaskCancellationHandler {
            while page.open {
                guard let wait = await askUsage(for: page) else { return }
                try? await Task.sleep(for: .milliseconds(wait))
            }
        } onCancel: {
            page.close()
        }
    }

    /// Asks once: after how many milliseconds to ask again, or nil for not at all.
    private func askUsage(for page: OpenPage) async -> Int? {
        do {
            // A question still waiting for the channel when the page closes isn't sent.
            let result = try await send(.hostUsage, allowed: { page.open })
            guard page.open else { return nil }
            if let now: MacUsage = SessionCore.ask(CoreCall("usage", with: resultData(result.data))) {
                usage.take(now)
                return now.again
            }
        } catch let failed as CommandFailed where failed.code == "unsupported" {
            usage = UsageHistory()
            return nil
        } catch {}
        return 2000
    }
}

/// Whether the page that asks is still there. It closes at once, from wherever its task is cancelled.
nonisolated private final class OpenPage: Sendable {
    private let closed = Mutex(false)
    var open: Bool { closed.withLock { !$0 } }
    func close() { closed.withLock { $0 = true } }
}
