import DenreiKit
import Foundation
import Network

/// Tells the Macs this device unpaired itself from on the local network
/// (docs/spec/06-security.md#unpairing), for a Mac no push reaches: one whose app gave this
/// device no address, whose address expired or was refused, or that doesn't take the push.
/// While the app is in the foreground, it looks for each such Mac with Bonjour and at its
/// last address, connects only to send `unpaired` (`UnpairChannel`), and keeps the record
/// until the Mac's `unpaired.ack` or until the record expires. Tries run when the app comes
/// to the foreground, when the network changes, when an unpairing is kept, and when Bonjour
/// shows one of the Macs, and otherwise with a backoff.
@MainActor
final class UnpairDelivery {
    typealias Send = @MainActor (PairedHost, DeviceKeys, _ still: @escaping @Sendable () async -> Bool) async throws(ConnectionError)
        -> UnpairChannel.Outcome

    /// Opens the channel and sends `unpaired`, as a test sets it. Otherwise `UnpairChannel`
    /// on the local network.
    var send: Send?
    /// The app's state; set by its owner.
    weak var model: (any PushHosts)?
    /// The wait between rounds: 30 s, doubling up to 10 minutes. A change of network, the app
    /// coming to the foreground, a new unpairing, or one of the Macs showing up with Bonjour
    /// ends it.
    static let retry: ClosedRange<Duration> = .seconds(30) ... .seconds(600)
    /// While waiting, the services Bonjour reports at once were there during the round just
    /// tried: only one that shows up after this long ends the wait.
    static let settle: Duration = .seconds(3)

    private let push: PushService
    private var active = false
    private var loop: Task<Void, Never>?
    /// Counts the loops started, so a loop that was stopped doesn't clear its successor.
    private var generation = 0
    private var waiting: Task<Void, Never>?
    /// Asked to try again while a round ran: the next starts at once.
    private var again = false
    /// Hosts whose `unpaired` is being tried on the channel open at Forget: not tried here
    /// until that is over (`release`). Held in memory only, so after a restart they are tried.
    private var held: Set<String> = []

    init(push: PushService) {
        self.push = push
    }

    /// The app came to the foreground: tries at once.
    func start() {
        active = true
        poke()
    }

    /// The app left the foreground: a try under way is called off (the record stays).
    func stop() {
        active = false
        generation += 1
        loop?.cancel()
        loop = nil
        waiting?.cancel()
        waiting = nil
    }

    /// Holds off `id` while its `unpaired` goes on an open channel.
    func hold(_ id: String) { held.insert(id) }

    /// That channel's try is over: tried here now, if it is still pending.
    func release(_ id: String) {
        held.remove(id)
        poke()
    }

    /// Tries at once (the network changed, or an unpairing was kept), if in the foreground.
    func poke() {
        guard active else { return }
        if loop != nil {
            again = true
            waiting?.cancel()
            return
        }
        generation += 1
        let mine = generation
        loop = Task { [weak self] in
            await self?.run()
            guard let self, generation == mine else { return }
            loop = nil
        }
    }

    private func run() async {
        var delay = Self.retry.lowerBound
        while active, !Task.isCancelled {
            again = false
            for record in due() {
                guard active, !Task.isCancelled else { return }
                await attempt(record)
            }
            let left = due()
            guard !left.isEmpty, active, !Task.isCancelled else {
                // A new one may have been kept as the last round ended.
                if again, active, !Task.isCancelled, !due().isEmpty { continue }
                return
            }
            if again {
                delay = Self.retry.lowerBound
                continue
            }
            await wait(delay, for: left)
            delay = again ? Self.retry.lowerBound : min(delay * 2, Self.retry.upperBound)
        }
    }

    /// The records to try now, after dropping those of no more use (past their time, or
    /// with no way to reach the Mac: also in a build without a gateway, where no push step
    /// drops them). Not one whose `unpaired` is still being tried on the channel open at
    /// Forget, nor one of a Mac paired here again.
    private func due() -> [Unpairing] {
        let now = unixNow()
        if let device = try? model?.deviceKeys().signer.publicKey {
            for record in push.unpairings.all
            where !record.kept(device: device, now: now) || !push.canPush && !record.findable(now: now) {
                push.unpairings.remove(record.id)
                Log.shared.add("unpairing: gave up on the Mac \(record.id.prefix(6)) (past its time, or no way to reach it)")
            }
        }
        return push.unpairings.all.filter { record in
            record.findable(now: now) && !held.contains(record.id) && model?.host(record.id) == nil
        }
    }

    private func attempt(_ record: Unpairing) async {
        guard let keys = try? model?.deviceKeys() else { return }
        let (id, enrollment) = (record.host.id, record.host.enrollment)
        // Right before `unpaired` goes: still to be told, and not paired here again.
        let still: @Sendable () async -> Bool = { [weak self] in
            await self?.pending(id.text, enrollment) ?? false
        }
        do throws(ConnectionError) {
            let outcome = try await (send ?? Self.local)(record.host, keys, still)
            Log.shared.add(outcome == .acknowledged
                ? "unpairing: the Mac \(id.text.prefix(6)) took this device's unpairing on the local network"
                : "unpairing: the Mac \(id.text.prefix(6)) no longer holds this pairing")
            push.unpairAcknowledged(host: id, enrollment: enrollment)
        } catch {
            Log.shared.add("unpairing: the Mac \(id.text.prefix(6)) not told on the local network: \(error.description)")
        }
    }

    private func pending(_ id: String, _ enrollment: Int64?) -> Bool {
        guard let record = push.unpairings.record(for: id) else { return false }
        return active && record.kind == .telling && record.host.enrollment == enrollment
            && !record.expired(now: unixNow()) && model?.host(id) == nil
    }

    private static func local(
        _ host: PairedHost, _ keys: DeviceKeys, _ still: @escaping @Sendable () async -> Bool
    ) async throws(ConnectionError) -> UnpairChannel.Outcome {
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0"
        let build = Int(Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "")
        return try await UnpairChannel.send(to: host, keys: keys, app: .init(version: version, build: build), still: still)
    }

    /// Waits `delay`, or until one of the Macs shows up with Bonjour, or `poke`.
    private func wait(_ delay: Duration, for records: [Unpairing]) async {
        let tags = Set(records.flatMap(\.host.discoveryTags))
        let task = Task {
            let start = ContinuousClock.now
            if !tags.isEmpty {
                do {
                    for try await _ in LocalBrowser.candidates(tags: tags, timeout: delay)
                    where ContinuousClock.now - start >= Self.settle {
                        return
                    }
                } catch {
                    // No local network access: the rest of the time is waited out.
                }
            }
            let left = delay - (ContinuousClock.now - start)
            if left > .zero { try? await Task.sleep(for: left) }
        }
        waiting = task
        await withTaskCancellationHandler { await task.value } onCancel: { task.cancel() }
        if waiting == task { waiting = nil }
    }
}
