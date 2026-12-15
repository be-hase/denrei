import ActivityKit
import Foundation
import RCAKit

/// This device's Live Activities (docs/spec/08-notifications.md#live-activities): one per
/// session, started here or by the Mac (push-to-start). For each, the app binds its update
/// token at the gateway and gives the host its push address (`liveactivity.token`) until the
/// host acknowledges it; an activity that ends here is told to the host (`liveactivity.end`).
@MainActor
@Observable
final class LiveActivities {
    /// What the app knows of one activity. Its host and session are the app's own (or the
    /// opened reference's), never what a push says.
    struct Record: Codable, Equatable {
        var activity: String
        var host: String
        var session: String
        /// The reference's id, for one the Mac started.
        var ref: String?
        /// The update token, hex, and its child binding.
        var token: String?
        var binding: Signed?
        /// The signature of the binding `binding` was made under: one renewed since asks
        /// for a new child binding.
        var parent: String?
        /// The address given to the host for `token`, and its generation.
        var address: Signed?
        var gen: UInt64?
        /// The newest generation the host acknowledged.
        var acked: UInt64 = 0
        /// The `liveactivity.token` command for `address`: sent again unchanged until acknowledged.
        var commandID: String?
        var sentAt: Date?
        /// Ended here: `liveactivity.end` waits to reach the host.
        var ending = false
        /// The latest sealed `liveactivity.end`s, whose results may come after `caught_up`.
        var endCommandIDs: [String]?
        /// The next try, after a failure (Unix seconds).
        var retryAt: UInt64?
        var tries = 0

        var pending: Bool { !ending && (gen.map { $0 > acked } ?? true) }
    }

    /// A device has at most this many activities on a host.
    static let perHost = 16

    private(set) var records: [String: Record] = [:]
    /// Why the last start here didn't happen, for the session view.
    var refusal: String?

    weak var model: AppModel?
    private let url: URL
    private var observing: Set<String> = []
    private var started = false
    private var working: Set<String> = []
    private var again: Set<String> = []

    init(directory: URL = URL.applicationSupportDirectory) {
        url = directory.appending(path: "live-activities.json")
        if let data = try? Data(contentsOf: url), let read = try? JSONDecoder().decode([String: Record].self, from: data) {
            records = read
        }
    }

    private func save() {
        guard let data = try? JSONEncoder().encode(records) else { return }
        try? data.write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        url.excludeFromBackup()
    }

    // MARK: Watching ActivityKit

    /// Watches the activities ActivityKit has (also those the Mac starts) and the
    /// push-to-start token. Once.
    func start() {
        guard !started else { return }
        started = true
        LiveActivityActions.stop = { [weak self] activity, gen in
            await self?.stop(activity: activity, gen: gen) ?? false
        }
        for activity in Activity<RCAActivityAttributes>.activities { watch(activity) }
        // Activities ActivityKit no longer has ended while the app wasn't running.
        let live = Set(Activity<RCAActivityAttributes>.activities.map(\.id))
        for (id, var r) in records where !live.contains(id) && !r.ending {
            r.ending = true
            r.retryAt = nil
            r.tries = 0
            records[id] = r
        }
        save()
        // What changed while the app wasn't running: a new token, an activity ended.
        for activity in Activity<RCAActivityAttributes>.activities where records[activity.id] != nil {
            if activity.activityState == .ended || activity.activityState == .dismissed {
                endedHere(activity.id)
            } else if let token = activity.pushToken {
                tokenChanged(activity.id, token)
            }
        }
        retry()
        Task { [weak self] in
            for await activity in Activity<RCAActivityAttributes>.activityUpdates {
                self?.watch(activity)
            }
        }
        Task { [weak self] in
            for await token in Activity<RCAActivityAttributes>.pushToStartTokenUpdates {
                self?.model?.push.registered(startToken: token)
            }
        }
    }

    private func watch(_ activity: Activity<RCAActivityAttributes>) {
        guard !observing.contains(activity.id) else { return }
        observing.insert(activity.id)
        if records[activity.id] == nil {
            guard adopt(activity) else { return }
        }
        Task { [weak self] in
            for await token in activity.pushTokenUpdates {
                self?.tokenChanged(activity.id, token)
            }
        }
        Task { [weak self] in
            for await state in activity.activityStateUpdates where state == .ended || state == .dismissed {
                self?.endedHere(activity.id)
                break
            }
        }
    }

    /// An activity the app has no record of: one the Mac started. Its reference must open
    /// from its host and be recent; otherwise it is ended at once.
    private func adopt(_ activity: Activity<RCAActivityAttributes>) -> Bool {
        let attributes = activity.attributes
        guard let model, !attributes.ref.isEmpty, Settings.shared.notificationPrefs.liveActivitiesOn,
              let connection = model.host(attributes.host),
              let keys = try? model.deviceKeys(), let box = try? model.boxKey(),
              let reference = try? LiveActivityReference.open(
                attributes.ref, host: connection.host, deviceID: keys.id, box: box, now: Int64(unixNow()))
        else {
            Log.shared.add("live activity: one that can't be verified ended")
            Task { await activity.end(nil, dismissalPolicy: .immediate) }
            return false
        }
        // A reference starts one activity: the same one again is a replay.
        guard !records.values.contains(where: { $0.ref == reference.id }) else {
            Log.shared.add("live activity: a reference used before; ended")
            Task { await activity.end(nil, dismissalPolicy: .immediate) }
            return false
        }
        replaceOthers(host: attributes.host, session: reference.session, keeping: activity.id)
        records[activity.id] = Record(
            activity: activity.id, host: attributes.host, session: reference.session, ref: reference.id)
        save()
        Log.shared.add("live activity: started by the Mac (\(activity.id.suffix(6)))")
        return true
    }

    /// A second activity for a session replaces the first (the host ends it there too).
    private func replaceOthers(host: String, session: String, keeping: String) {
        for (id, r) in records where r.host == host && r.session == session && id != keeping && !r.ending {
            if let old = Activity<RCAActivityAttributes>.activities.first(where: { $0.id == id }) {
                Task { await old.end(nil, dismissalPolicy: .immediate) }
            }
            endedHere(id)
        }
    }

    // MARK: Starting here

    /// The session's activity, if one runs.
    func tracking(host: String, session: String) -> Bool {
        records.values.contains { $0.host == host && $0.session == session && !$0.ending }
    }

    /// Starts an activity for a session that is rc on (on a send, a launch, or by hand), with
    /// what the channel shows. Nothing if one runs, Live Activities are off, or the host has
    /// as many as it takes.
    @discardableResult
    func start(_ session: SessionModel, on connection: HostConnection, byHand: Bool = false) -> Bool {
        refusal = nil
        let prefs = Settings.shared.notificationPrefs
        guard prefs.liveActivitiesOn else {
            if byHand { refusal = String(localized: "Live Activities are off in Notifications settings.") }
            return false
        }
        guard session.summary.rc, session.summary.status != .closed else {
            if byHand { refusal = String(localized: "Only a session under remote control can be shown.") }
            return false
        }
        guard !tracking(host: connection.id, session: session.id) else { return true }
        guard ActivityAuthorizationInfo().areActivitiesEnabled else {
            if byHand { refusal = String(localized: "Live Activities are turned off for rca in Settings.") }
            return false
        }
        guard records.values.count(where: { $0.host == connection.id && !$0.ending }) < Self.perHost else {
            if byHand { refusal = String(localized: "This Mac already shows 16 Live Activities on this iPhone.") }
            return false
        }
        let content = Self.content(of: session, standard: prefs.liveActivity == "standard")
        do {
            let activity = try Activity.request(
                attributes: RCAActivityAttributes(host: connection.id, ref: ""),
                content: ActivityContent(state: content, staleDate: Date.now.addingTimeInterval(3600)),
                pushType: .token)
            replaceOthers(host: connection.id, session: session.id, keeping: activity.id)
            records[activity.id] = Record(activity: activity.id, host: connection.id, session: session.id)
            save()
            watch(activity)
            return true
        } catch {
            Log.shared.add("live activity: cannot start: \(error)")
            if byHand { refusal = String(localized: "The Live Activity couldn't start.") }
            return false
        }
    }

    /// Ends the session's activity, by hand.
    func end(host: String, session: String) {
        for (id, r) in records where r.host == host && r.session == session && !r.ending {
            if let activity = Activity<RCAActivityAttributes>.activities.first(where: { $0.id == id }) {
                Task { await activity.end(nil, dismissalPolicy: .immediate) }
            }
            endedHere(id)
        }
    }

    /// What a new activity shows, from the session as the channel has it.
    static func content(of session: SessionModel, standard: Bool, now: Date = .now) -> LiveActivityContent {
        let s = session.summary
        let state: LiveActivityContent.State =
            session.approval != nil ? .needsYou : s.turn == .idle ? .idle : .running
        let dir = s.cwd.split(separator: "/").last.map(String.init)
        // When it entered the state, as the Mac counts it; now if the channel didn't say.
        let since: Int? = switch state {
        case .needsYou: session.approvalAt
        case .running: session.turnStarted.map { max($0, session.resolvedAt ?? 0) }
        default: session.idleSince
        }
        let nowS = Int(now.timeIntervalSince1970)
        return LiveActivityContent(
            agent: s.agent.rawValue, label: s.label, state: state, since: min(since ?? nowS, nowS),
            started: session.turnStarted, gen: session.turnGen.map(Int.init), dir: standard ? dir : nil,
            tool: standard ? session.currentTool : nil)
    }

    // MARK: Tokens

    private func tokenChanged(_ id: String, _ token: Data) {
        guard var r = records[id], !r.ending else { return }
        let hex = token.map { String(format: "%02x", $0) }.joined()
        guard hex != r.token else { return }
        r.token = hex
        r.binding = nil
        r.address = nil
        r.gen = nil
        r.commandID = nil
        r.retryAt = nil
        r.tries = 0
        records[id] = r
        save()
        Task { await send(id) }
    }

    /// Gives the hosts what they lack: addresses not acknowledged, ends not told. From the
    /// app's periodic run and when a channel comes up.
    func retry() {
        let now = unixNow()
        let keys = try? model?.deviceKeys()
        for (id, r) in records where r.retryAt.map({ $0 <= now }) ?? true {
            if r.ending || r.pending || rebinds(r, keys: keys) { Task { await send(id) } }
        }
    }

    /// Whether the activity's child binding was made under a binding since renewed (or has
    /// expired): it is asked for again, and the host given a new address.
    private func rebinds(_ r: Record, keys: DeviceKeys?) -> Bool {
        guard !r.ending, r.token != nil, let binding = r.binding, let model, let keys else { return false }
        return !model.push.current(activityBinding: binding, parent: r.parent, keys: keys)
    }

    /// No child binding is asked for before this (Unix seconds): the gateway's `Retry-After`,
    /// which counts for every activity under the same binding.
    private var bindAfter: UInt64 = 0

    /// Tried again later: after a backoff, and not before the gateway's `Retry-After`.
    private func failed(_ id: String, retryAfter: UInt64? = nil) {
        guard var r = records[id] else { return }
        r.tries += 1
        r.retryAt = unixNow() + max(min(UInt64(30) << UInt64(min(r.tries, 6)), 1800), retryAfter ?? 0)
        records[id] = r
        save()
    }

    /// Sends the activity's address (or its end) to its host: over the channel when there is
    /// one, otherwise sealed. One at a time per activity; a change meanwhile (a new token,
    /// the end) is taken up once the current one is done.
    private func send(_ id: String) async {
        guard !working.contains(id) else {
            again.insert(id)
            return
        }
        working.insert(id)
        await sendOnce(id)
        working.remove(id)
        if again.remove(id) != nil { await send(id) }
    }

    /// A token's command is sent again unchanged only while the host still takes it: one
    /// older than this gets a fresh generation and command (the host refuses commands more
    /// than 10 minutes old, and a push may wait 8 minutes on the way).
    static let commandFreshFor: TimeInterval = 90

    private func sendOnce(_ id: String) async {
        guard let model, let keys = try? model.deviceKeys(), var r = records[id] else { return }
        guard let connection = model.host(r.host) else {
            // The host was forgotten: nothing to tell.
            records[id] = nil
            save()
            return
        }
        if r.ending {
            await sendEnd(r, connection: connection, keys: keys)
            return
        }
        guard r.pending || rebinds(r, keys: keys), let token = r.token else { return }
        /// Still the same activity, token and not ending, after a wait.
        func current() -> Bool { records[id].map { $0.token == token && !$0.ending } ?? false }
        do {
            if r.binding.map({ !model.push.current(activityBinding: $0, parent: r.parent, keys: keys) }) ?? true {
                guard unixNow() >= bindAfter else {
                    records[id]?.retryAt = bindAfter
                    save()
                    return
                }
                let (binding, parent) = try await model.push.activityBinding(token: token, keys: keys)
                guard current() else { return }
                r = records[id] ?? r
                r.binding = binding
                r.parent = parent
                r.address = nil
            }
            guard let binding = r.binding else { return }
            if r.address == nil || r.sentAt.map({ Date.now.timeIntervalSince($0) > Self.commandFreshFor }) ?? true {
                let (address, gen) = try model.push.activityAddress(binding: binding, host: connection.host, keys: keys)
                r.address = address
                r.gen = gen
                r.commandID = UUIDv7.make()
                r.sentAt = .now
            }
            records[id] = r
            save()
        } catch {
            Log.shared.add("live activity: cannot bind its token: \(error)")
            let after = (error as? GatewayError)?.retryAfter ?? (error as? ConnectionError)?.retryAfter
            if let after { bindAfter = max(bindAfter, unixNow() + after) }
            failed(id, retryAfter: after)
            return
        }
        guard let address = r.address, let commandID = r.commandID, let sentAt = r.sentAt else { return }
        // The reference goes until the host has taken the activity; later tokens need none.
        let op = Command.Op.liveActivityToken(
            activity: id, session: r.session, address: address, ref: r.acked == 0 ? r.ref : nil)
        if connection.state == .online {
            do {
                let result = try await connection.send(op, commandID: commandID, sentAt: sentAt)
                if case .object(let data)? = result.data, case .integer(let gen)? = data["gen"], gen >= 0 {
                    acked(host: connection.host.id, activity: id, gen: UInt64(gen))
                }
            } catch let failed as HostConnection.CommandFailed {
                guard records[id]?.commandID == commandID else { return }
                if Self.ends.contains(failed.code ?? "") {
                    refused(id, code: failed.code)
                } else {
                    Log.shared.add("live activity: token not taken (\(failed.code ?? "?")); tried again")
                    self.failed(id)
                }
            } catch {
                failed(id)
            }
        } else {
            let json = (try? JSONEncoder().encode(Command(op, commandID: commandID, sentAt: sentAt))) ?? Data()
            // Sent or not, tried again until the host acknowledges it (a quiet push).
            let sent = await model.push.post(sealed: json, to: connection, keys: keys)
            failed(id, retryAfter: sent.retryAfter)
        }
    }

    /// Refusals of a token that end the activity: the host won't show it.
    static let ends: Set<String> = ["bad_ref", "no_session", "rc_off", "ended", "limit", "bad_request"]

    /// Tells the host the activity ended. Over a channel its answer settles it; a sealed one
    /// is sent again (it is idempotent) until a channel does.
    private func sendEnd(_ r: Record, connection: HostConnection, keys: DeviceKeys) async {
        let op = Command.Op.liveActivityEnd(activity: r.activity)
        if connection.state == .online {
            do {
                _ = try await connection.send(op)
                done(r.activity)
            } catch let failed as HostConnection.CommandFailed where failed.code == "bad_request" {
                done(r.activity)
            } catch {
                failed(r.activity)
            }
            return
        }
        let command = Command(op)
        guard let model, let json = try? JSONEncoder().encode(command) else { return }
        if var kept = records[r.activity] {
            kept.endCommandIDs = Array(((kept.endCommandIDs ?? []) + [command.commandID]).suffix(8))
            records[r.activity] = kept
            save()
        }
        let sent = await model.push.post(sealed: json, to: connection, keys: keys)
        failed(r.activity, retryAfter: sent.retryAfter)
    }

    /// The result of a sealed command of an activity's, given after `caught_up`: true if it
    /// is one.
    func late(_ result: CommandResult, host: String) -> Bool {
        let id = result.id ?? result.commandID
        if let r = records.values.first(where: { $0.host == host && $0.endCommandIDs?.contains(id) == true }) {
            if result.ok || result.code == "bad_request" { done(r.activity) }
            return true
        }
        guard let r = records.values.first(where: { $0.host == host && $0.commandID == id }) else { return false }
        if r.ending { return true }
        if result.ok {
            if case .object(let data)? = result.data, case .integer(let gen)? = data["gen"], gen >= 0 {
                acked(host: host, activity: r.activity, gen: UInt64(gen))
            }
        } else if Self.ends.contains(result.code ?? "") {
            refused(r.activity, code: result.code)
        } else {
            Log.shared.add("live activity: token not taken (\(result.code ?? "?")); tried again")
        }
        return true
    }

    /// The host knows the activity ended: its record goes (unless it changed meanwhile).
    private func done(_ id: String) {
        guard records[id]?.ending == true else { return }
        records[id] = nil
        save()
    }

    /// The host acknowledged generation `gen` of the activity's address.
    func acked(host: KeyID, activity: String, gen: UInt64) {
        acked(host: host.text, activity: activity, gen: gen)
    }

    private func acked(host: String, activity: String, gen: UInt64) {
        guard var r = records[activity], r.host == host, gen > r.acked, gen <= (r.gen ?? 0) else { return }
        r.acked = gen
        r.retryAt = nil
        r.tries = 0
        records[activity] = r
        save()
    }

    /// The host refused the activity: it ends here (the host has nothing to end).
    private func refused(_ id: String, code: String?) {
        Log.shared.add("live activity: refused (\(code ?? "?"))")
        records[id] = nil
        save()
        if let activity = Activity<RCAActivityAttributes>.activities.first(where: { $0.id == id }) {
            Task { await activity.end(nil, dismissalPolicy: .immediate) }
        }
    }

    /// The activity ended on this device (by the user, the host, or iOS): the host is told.
    private func endedHere(_ id: String) {
        guard var r = records[id], !r.ending else { return }
        r.ending = true
        r.retryAt = nil
        r.tries = 0
        records[id] = r
        save()
        Task { await send(id) }
    }

    // MARK: Buttons

    /// The session an activity shows, as the app recorded it.
    func target(of activity: String) -> (host: String, session: String)? {
        records[activity].map { ($0.host, $0.session) }
    }

    /// Stop: `turn.stop` for turn `gen`, to the recorded host and session. Over the channel
    /// when one is up; otherwise sealed, through the outbox like a notification's Stop, so a
    /// channel confirms it. What couldn't be sent, or was refused, is told in a notification.
    func stop(activity: String, gen: Int) async -> Bool {
        guard let model, let r = records[activity], !r.ending, let connection = model.host(r.host) else {
            Log.shared.add("live activity: Stop with nothing recorded to act on")
            await self.model?.notifier.tell(
                String(localized: "Not stopped: rca no longer tracks this session. Open rca to stop it."), opening: nil)
            return false
        }
        let target = OpenTarget(host: r.host, session: r.session)
        let op = Command.Op.turnStop(session: r.session, gen: Int64(gen))
        // One command id for both ways: the host runs it once.
        let commandID = UUIDv7.make()
        if connection.state == .online {
            do {
                let result = try await connection.send(op, commandID: commandID)
                Log.shared.add("live activity: Stop sent")
                // Taken, with something to say (nothing was running, say).
                if let message = result.message {
                    await model.notifier.tell(String(localized: "Stop: \(message)"), opening: target)
                }
                return true
            } catch let failed as HostConnection.CommandFailed {
                Log.shared.add("live activity: Stop refused (\(failed.code ?? "?"))")
                await model.notifier.tell(String(localized: "Not stopped: \(failed.description)"), opening: target)
                return false
            } catch {
                // The channel ended on the way: sealed instead.
            }
        }
        guard let keys = try? model.deviceKeys(), let post = model.push.actionPost else {
            Log.shared.add("live activity: Stop with no device keys or gateway")
            await model.notifier.tell(
                String(localized: "Not stopped: the Mac can't be reached from here. Open rca to stop the turn."),
                opening: target)
            return false
        }
        let sender = ActionSender(outbox: model.notifier.outbox, post: post)
        let outcome = await sender.send(Command(op, commandID: commandID), host: connection.host, session: r.session, summary: "Stop", keys: keys)
        Log.shared.add("live activity: Stop \(outcome)")
        switch outcome {
        case .sent:
            connection.flushOutbox()
            return true
        case .notSent, .tooLarge:
            // In the outbox: a channel up now sends it; otherwise the next one does, if soon.
            if connection.state == .online {
                connection.flushOutbox()
                return true
            }
            await model.notifier.tell(String(localized: "Not sent — open rca to retry"), opening: target)
            return false
        case .notKept:
            await model.notifier.tell(
                String(localized: "Not stopped: the outbox can't take it. Open rca to stop the turn."), opening: target)
            return false
        case .refused:
            // The same Stop is already in the outbox.
            return true
        }
    }

    /// Live Activities turned off: they end here too, at once.
    func preferencesChanged() {
        guard !Settings.shared.notificationPrefs.liveActivitiesOn else { return }
        for (id, r) in records where !r.ending {
            if let activity = Activity<RCAActivityAttributes>.activities.first(where: { $0.id == id }) {
                Task { await activity.end(nil, dismissalPolicy: .immediate) }
            }
            endedHere(id)
        }
    }

    /// The host was forgotten: its activities end.
    func forget(host: String) {
        for (id, r) in records where r.host == host {
            records[id] = nil
            if let activity = Activity<RCAActivityAttributes>.activities.first(where: { $0.id == id }) {
                Task { await activity.end(nil, dismissalPolicy: .immediate) }
            }
        }
        save()
    }
}
