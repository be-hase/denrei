import BackgroundTasks
import Foundation
import UserNotifications

/// Keeps the app running in the background while Macs are kept connected, as a continued
/// processing task (docs/spec/07-ios-app.md#lifecycle). Opening a Mac, or connecting to one,
/// is the user's request to connect to it, so the connection is the work the task continues.
/// iOS shows the task in a Live Activity, where the user can stop it, and may end it itself;
/// then the app lets the connections go as it does on going to the background.
@MainActor
final class StayConnected {
    /// A kept Mac's name and connection, for the notification when it connects.
    struct Status: Equatable {
        var mac: String
        var online: Bool
    }

    /// Submitted, not started yet: its identifier.
    private var pending: String?
    private var running: (id: String, task: BGContinuedProcessingTask)?
    /// Stopped by the user or iOS: not begun again until the user opens or connects to a Mac.
    private var declined = false
    private var ticker: Task<Void, Never>?
    private var last: [String: Status] = [:]
    /// Keeps the app running from the submission until the task starts, or the wait for it
    /// ends: the connections it covers stay up meanwhile.
    private var hold: BackgroundTask?

    /// Whether a task was submitted or runs.
    var keeping: Bool { running != nil || pending != nil }
    /// The kept Macs, by id.
    var statuses: (() -> [String: Status])?
    /// The task ended without the app ending it (iOS or the user, or it never started): the
    /// Macs are let go if the app is in the background. Called before the task completes, so
    /// the app still runs to start closing.
    var ended: (() -> Void)?
    /// Whether the app is in the background, for the notification when a Mac connects.
    var inBackground: (() -> Bool)?

    private static let tick: Duration = .seconds(5)
    /// How long a submitted task may take to start before the Macs are let go.
    private static let startWithin: Duration = .seconds(3)

    /// Macs are kept: a task begins, unless one runs. `asked`: the user opened or connected to
    /// a Mac, which asks again for a task they stopped; otherwise the app came back to them.
    func begin(asked: Bool) {
        if asked { declined = false }
        guard !keeping, !declined, let bundle = Bundle.main.bundleIdentifier else { return }
        let id = "\(bundle).connection.\(UUID().uuidString)"
        let registered = BGTaskScheduler.shared.register(forTaskWithIdentifier: id, using: .main) { [weak self] task in
            MainActor.assumeIsolated {
                guard let self, let task = task as? BGContinuedProcessingTask, self.pending == id else {
                    task.setTaskCompleted(success: false)
                    return
                }
                self.started(task, id: id)
            }
        }
        guard registered else {
            Log.shared.add("stay connected: couldn't register \(id)")
            return
        }
        // The text stays as submitted: iOS shows the task's banner again when it changes.
        let request = BGContinuedProcessingTaskRequest(
            identifier: id, title: "denrei", subtitle: String(localized: "Keeping your Macs connected"))
        request.strategy = .fail
        do {
            try BGTaskScheduler.shared.submit(request)
            pending = id
            hold = BackgroundTask(name: "denrei.stay")
            Log.shared.add("stay connected: submitted")
        } catch {
            Log.shared.add("stay connected: not submitted: \(error)")
            return
        }
        Task { [weak self] in
            try? await Task.sleep(for: Self.startWithin)
            guard let self, pending == id else { return }
            Log.shared.add("stay connected: didn't start")
            BGTaskScheduler.shared.cancel(taskRequestWithIdentifier: id)
            pending = nil
            ended?()
            hold?.end()
            hold = nil
        }
    }

    /// Ends the task, if any: no Mac is kept.
    func end() {
        if let pending { BGTaskScheduler.shared.cancel(taskRequestWithIdentifier: pending) }
        pending = nil
        hold?.end()
        hold = nil
        finish(success: true)
    }

    private func started(_ task: BGContinuedProcessingTask, id: String) {
        pending = nil
        hold?.end()
        hold = nil
        running = (id, task)
        last = statuses?() ?? [:]
        Log.shared.add("stay connected: running")
        // The work has no end of its own: progress counts the ticks it has kept the Macs, so
        // iOS sees it moving.
        task.progress.totalUnitCount = 12
        task.progress.completedUnitCount = 0
        task.expirationHandler = { @Sendable [weak self] in
            Task { @MainActor in self?.expired(id) }
        }
        ticker = Task { [weak self] in
            while !Task.isCancelled {
                guard self?.step() != nil else { return }
                try? await Task.sleep(for: Self.tick)
            }
        }
    }

    private func step() {
        guard let running else { return }
        let p = running.task.progress
        p.completedUnitCount += 1
        p.totalUnitCount = p.completedUnitCount + 12
        let now = statuses?() ?? [:]
        if inBackground?() == true {
            for (id, s) in now where s.online && last[id]?.online != true { notifyConnected(id: id, mac: s.mac) }
        }
        last = now
    }

    private func expired(_ id: String) {
        guard running?.id == id else { return }
        Log.shared.add("stay connected: ended by iOS or the user")
        declined = true
        ended?()
        finish(success: false)
    }

    private func finish(success: Bool) {
        ticker?.cancel()
        ticker = nil
        running?.task.setTaskCompleted(success: success)
        running = nil
        last = [:]
    }

    private func notifyConnected(id: String, mac: String) {
        let content = UNMutableNotificationContent()
        content.title = "denrei"
        content.body = String(localized: "Connected to \(mac)")
        let request = UNNotificationRequest(identifier: "denrei.connected.\(id)", content: content, trigger: nil)
        UNUserNotificationCenter.current().add(request)
    }
}
