import Foundation

/// Runs `work`, but returns `fallback` once `limit` has passed, and cancels `work`. It
/// doesn't wait for a cancelled `work` to wind down (a request that ignores cancellation, say).
/// It can't cut into a stretch of `work` that runs without suspending on the main actor:
/// nothing else runs there meanwhile, the timer included. Those stretches are short here
/// (sealing, JSON, small file writes); the waits are on the network, and they suspend. A
/// `work` that ends after the deadline still gets `fallback`: the time is up either way.
@MainActor
func withDeadline<T: Sendable>(
    _ limit: Duration, fallback: T, _ work: @escaping @MainActor @Sendable () async -> T
) async -> T {
    // Fixed now: the timer may get the main actor late, and must not start counting then.
    let deadline = ContinuousClock.now + limit
    let race = DeadlineRace<T>()
    return await withCheckedContinuation { continuation in
        race.continuation = continuation
        race.worker = Task {
            let value = await work()
            // Read after the work: it may have held the main actor past the deadline, before
            // the timer could run.
            race.finish(ContinuousClock.now < deadline ? value : fallback)
        }
        race.timer = Task {
            try? await Task.sleep(until: deadline, clock: .continuous)
            race.finish(fallback)
        }
    }
}

/// The first of `withDeadline`'s work and timer to finish.
@MainActor
private final class DeadlineRace<T: Sendable> {
    var continuation: CheckedContinuation<T, Never>?
    var worker: Task<Void, Never>?
    var timer: Task<Void, Never>?

    func finish(_ value: T) {
        guard let continuation else { return }
        self.continuation = nil
        continuation.resume(returning: value)
        worker?.cancel()
        timer?.cancel()
    }
}
