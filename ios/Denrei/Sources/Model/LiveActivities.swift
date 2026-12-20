import ActivityKit
import DenreiKit
import Foundation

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
        /// The host took the reference (acknowledged a token sent with it): it isn't sent
        /// again, also not after pairing again.
        var refTaken: Bool?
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
        /// The latest `liveactivity.token` commands, whose results may come late (after a
        /// new token, or after `caught_up`).
        var tokenCommandIDs: [String]?
        /// Ended here: `liveactivity.end` waits to reach the host.
        var ending = false
        /// The latest sealed `liveactivity.end`s, whose results may come after `caught_up`.
        var endCommandIDs: [String]?
        /// When it ended here (Unix seconds): the end is told for as long as the host keeps
        /// its end marker, no longer.
        var endedAt: UInt64?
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
    /// The references that started an activity here, by id, with their time: one is used
    /// once, also after its activity is gone, for as long as it could be opened.
    private var usedRefs: [String: Int64] = [:]
    private let refsURL: URL
    /// What watches each activity, until it ends.
    private var observing: [String: [Task<Void, Never>]] = [:]
    private var started = false
    private var working: Set<String> = []
    private var again: Set<String> = []

    init(directory: URL = URL.applicationSupportDirectory) {
        url = directory.appending(path: "live-activities.json")
        refsURL = directory.appending(path: "live-activity-refs.json")
        if let data = try? Data(contentsOf: url), let read = try? JSONDecoder().decode([String: Record].self, from: data) {
            records = read
        }
        if let data = try? Data(contentsOf: refsURL), let read = try? JSONDecoder().decode([String: Int64].self, from: data) {
            usedRefs = read
        }
    }

    private func save() {
        guard let data = try? JSONEncoder().encode(records) else { return }
        try? data.write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        url.excludeFromBackup()
    }

    /// A reference that started an activity here: kept until it couldn't be opened any more.
    private func used(_ reference: LiveActivityReference) {
        let now = Int64(unixNow())
        usedRefs = usedRefs.filter { now - $0.value <= LiveActivityReference.maxAge + 300 }
        usedRefs[reference.id] = reference.at
        guard let data = try? JSONEncoder().encode(usedRefs) else { return }
        try? data.write(to: refsURL, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        refsURL.excludeFromBackup()
    }

    /// How long an end is told: the host keeps its end marker this long (iOS's longest
    /// activity), after which a token for the activity can't come any more.
    static let endFor: UInt64 = 8 * 3600

    // MARK: Watching ActivityKit

    /// Watches the activities ActivityKit has (also those the Mac starts) and the
    /// push-to-start token. Once.
    func start() {
        guard !started else { return }
        started = true
        LiveActivityActions.stop = { [weak self] activity, gen in
            await self?.stop(activity: activity, gen: gen) ?? false
        }
        for activity in Activity<DenreiActivityAttributes>.activities { watch(activity) }
        // Activities ActivityKit no longer has ended while the app wasn't running.
        let live = Set(Activity<DenreiActivityAttributes>.activities.map(\.id))
        for (id, var r) in records where !live.contains(id) && !r.ending {
            r.ending = true
            r.endedAt = unixNow()
            r.retryAt = nil
            r.tries = 0
            records[id] = r
        }
        save()
        // A detail level lowered while the app wasn't running applies here too.
        reduceDetail()
        // What changed while the app wasn't running: a new token, an activity ended.
        for activity in Activity<DenreiActivityAttributes>.activities where records[activity.id] != nil {
            if activity.activityState == .ended || activity.activityState == .dismissed {
                endedHere(activity.id)
            } else if let token = activity.pushToken {
                tokenChanged(activity.id, token)
            }
        }
        retry()
        Task { [weak self] in
            for await activity in Activity<DenreiActivityAttributes>.activityUpdates {
                self?.watch(activity)
            }
        }
        Task { [weak self] in
            for await token in Activity<DenreiActivityAttributes>.pushToStartTokenUpdates {
                self?.model?.push.registered(startToken: token)
            }
        }
    }

    private func watch(_ activity: Activity<DenreiActivityAttributes>) {
        guard observing[activity.id] == nil else { return }
        observing[activity.id] = []
        if records[activity.id] == nil {
            guard adopt(activity) else { return }
        }
        let id = activity.id
        observing[id] = [
            Task { [weak self] in
                for await token in activity.pushTokenUpdates {
                    self?.tokenChanged(id, token)
                }
            },
            Task { [weak self] in
                for await state in activity.activityStateUpdates where state == .ended || state == .dismissed {
                    self?.endedHere(id)
                    break
                }
                self?.retire(id)
            },
        ]
    }

    /// The activity ended: nothing watches it any more.
    private func retire(_ id: String) {
        for task in observing.removeValue(forKey: id) ?? [] { task.cancel() }
    }

    /// An activity the app has no record of: one the Mac started. Its reference must open
    /// from its host and be recent; otherwise it is ended at once.
    private func adopt(_ activity: Activity<DenreiActivityAttributes>) -> Bool {
        let attributes = activity.attributes
        let prefs = Settings.shared.notificationPrefs
        guard let model, !attributes.ref.isEmpty, prefs.liveActivitiesOn, prefs.liveActivityStart,
              let connection = model.host(attributes.host),
              let keys = try? model.deviceKeys(), let box = try? model.boxKey(),
              let reference = try? LiveActivityReference.open(
                attributes.ref, host: connection.host, deviceID: keys.id, box: box, now: Int64(unixNow()))
        else {
            Log.shared.add("live activity: one that can't be verified ended")
            Task { await activity.end(nil, dismissalPolicy: .immediate) }
            return false
        }
        // A reference starts one activity: the same one again is a replay, also once its
        // activity is gone.
        guard usedRefs[reference.id] == nil, !records.values.contains(where: { $0.ref == reference.id }) else {
            Log.shared.add("live activity: a reference used before; ended")
            Task { await activity.end(nil, dismissalPolicy: .immediate) }
            return false
        }
        used(reference)
        // The session's other activity is replaced only once the host has taken this one
        // (`acked`): a replay the host refuses doesn't end it.
        records[activity.id] = Record(
            activity: activity.id, host: attributes.host, session: reference.session, ref: reference.id)
        save()
        Log.shared.add("live activity: started by the Mac (\(activity.id.suffix(6)))")
        return true
    }

    /// A second activity for a session replaces the first (the host ends it there too).
    private func replaceOthers(host: String, session: String, keeping: String) {
        for (id, r) in records where r.host == host && r.session == session && id != keeping && !r.ending {
            if let old = Activity<DenreiActivityAttributes>.activities.first(where: { $0.id == id }) {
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
            if byHand { refusal = String(localized: "Live Activities are turned off for denrei in Settings.") }
            return false
        }
        guard records.values.count(where: { $0.host == connection.id && !$0.ending }) < Self.perHost else {
            if byHand { refusal = String(localized: "This Mac already shows 16 Live Activities on this iPhone.") }
            return false
        }
        let content = Self.content(of: session, standard: prefs.liveActivity == "standard")
        do {
            let activity = try Activity.request(
                attributes: DenreiActivityAttributes(host: connection.id, ref: ""),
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
            if let activity = Activity<DenreiActivityAttributes>.activities.first(where: { $0.id == id }) {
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

    /// Whether an end waits to be settled by a channel to `host`.
    func ending(host: String) -> Bool {
        records.values.contains { $0.host == host && $0.ending }
    }

    /// Gives the hosts what they lack: addresses not acknowledged, ends not told. From the
    /// app's periodic run and when a channel comes up.
    func retry() {
        let now = unixNow()
        // An end the host hasn't taken in time (one that always refuses it) is let go.
        for (id, r) in records where r.ending && r.endedAt == nil { records[id]?.endedAt = now }
        for (id, r) in records where r.ending && now >= (r.endedAt ?? now) + Self.endFor {
            Log.shared.add("live activity: its end not taken in time; let go")
            records[id] = nil
        }
        save()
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
                let commandID = UUIDv7.make()
                r.commandID = commandID
                r.tokenCommandIDs = Array(((r.tokenCommandIDs ?? []) + [commandID]).suffix(8))
                r.sentAt = .now
            }
            records[id] = r
            save()
        } catch {
            Log.shared.add("live activity: cannot bind its token: \(error)")
            failed(id, retryAfter: (error as? GatewayError)?.retryAfter ?? (error as? ConnectionError)?.retryAfter)
            return
        }
        guard let address = r.address, let commandID = r.commandID, let sentAt = r.sentAt else { return }
        // The reference goes until the host has taken the activity; later tokens need none.
        let op = Command.Op.liveActivityToken(
            activity: id, session: r.session, address: address, ref: r.refTaken == true || r.acked > 0 ? nil : r.ref)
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
            let sent = await model.push.post(sealed: json, to: connection, keys: keys, urgent: true)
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
        let sent = await model.push.post(sealed: json, to: connection, keys: keys, urgent: true)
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
        guard let r = records.values.first(where: {
            $0.host == host && ($0.commandID == id || $0.tokenCommandIDs?.contains(id) == true)
        }) else { return false }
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
        retire(id)
    }

    /// The host acknowledged generation `gen` of the activity's address.
    func acked(host: KeyID, activity: String, gen: UInt64) {
        acked(host: host.text, activity: activity, gen: gen)
    }

    private func acked(host: String, activity: String, gen: UInt64) {
        guard var r = records[activity], r.host == host, gen > r.acked, gen <= (r.gen ?? 0) else { return }
        // The host has it: the session's other activity goes, and its reference is taken.
        if r.acked == 0, !r.ending { replaceOthers(host: r.host, session: r.session, keeping: activity) }
        if r.ref != nil { r.refTaken = true }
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
        retire(id)
        if let activity = Activity<DenreiActivityAttributes>.activities.first(where: { $0.id == id }) {
            Task { await activity.end(nil, dismissalPolicy: .immediate) }
        }
    }

    /// The activity ended on this device (by the user, the host, or iOS): the host is told.
    private func endedHere(_ id: String) {
        guard var r = records[id], !r.ending else { return }
        r.ending = true
        r.endedAt = unixNow()
        r.retryAt = nil
        r.tries = 0
        records[id] = r
        save()
        // A channel settles the end; a sealed one only tells it.
        model?.want(r.host)
        Task { await send(id) }
    }

    // MARK: Buttons

    /// The session an activity shows, as the app recorded it.
    func target(of activity: String) -> (host: String, session: String)? {
        records[activity].map { ($0.host, $0.session) }
    }

    /// Stop: `turn.stop` for the content's `gen` to the host and session the app recorded.
    /// The content is the gateway's to change: when the app knows the session's turn, it
    /// stops only that turn, and only if it is the one shown. The command is kept in the
    /// outbox, with the time of the tap, before it goes anywhere: over the channel when one
    /// is up (sealed too if the channel doesn't take it in time), otherwise sealed (for a few
    /// seconds at most), and otherwise on the next channel. What couldn't be sent, or was refused, is
    /// told in a notification that opens the session.
    func stop(activity: String, gen: Int) async -> Bool {
        guard let model, let r = records[activity], !r.ending, let connection = model.host(r.host) else {
            Log.shared.add("live activity: Stop with nothing recorded to act on")
            await self.model?.notifier.tell(
                String(localized: "Not stopped: denrei no longer tracks this session. Open denrei to stop it."), opening: nil)
            return false
        }
        let target = OpenTarget(host: r.host, session: r.session)
        let turn = Int64(gen)
        // What the app knows of the session decides over the content: a turn other than the
        // one shown is never stopped from here. Known once the channel has caught up (before,
        // the host checks the turn shown).
        if connection.caughtUp, let session = connection.sessions[r.session] {
            guard session.summary.turn != .idle else {
                await model.notifier.tell(String(localized: "Not stopped: nothing is running in this session."), opening: target)
                return false
            }
            if let own = session.turnGen, own != turn {
                await model.notifier.tell(
                    String(localized: "Not stopped: the turn shown has ended, and another one runs. Open denrei to stop it."),
                    opening: target)
                return false
            }
        }
        let entry: OutboxEntry
        do {
            entry = try OutboxEntry(
                command: Command(.turnStop(session: r.session, gen: turn)), host: r.host, session: r.session,
                summary: "Stop")
            // The same Stop waits already.
            guard try model.notifier.outbox.add(entry) else { return true }
        } catch {
            Log.shared.add("live activity: Stop not kept: \(error)")
            await model.notifier.tell(
                String(localized: "Not stopped: the outbox can't take it. Open denrei to stop the turn."), opening: target)
            return false
        }
        // Over the channel: its result (a refusal, or what the Mac says) is told as the
        // outbox's are. One the channel doesn't take in time goes sealed too (the Mac runs
        // it once).
        model.want(r.host)
        if connection.state == .online {
            connection.flushOutbox()
            if await written(entry.commandID, outbox: model.notifier.outbox) { return true }
        }
        guard let keys = try? model.deviceKeys(), let post = model.push.actionPost else {
            Log.shared.add("live activity: Stop with no channel or gateway")
            await model.notifier.tell(
                String(localized: "Not sent yet: denrei can't reach the Mac from here. It goes when denrei next connects to it, within 10 minutes."),
                opening: target)
            return false
        }
        let host = connection.host, json = entry.json
        let sent = await withDeadline(Self.stopFor, fallback: false) {
            guard let body = try? SealedPush.toHost(json, host: host, keys: keys, urgent: true) else { return false }
            do {
                try await post(body)
                return true
            } catch {
                return false
            }
        }
        Log.shared.add("live activity: Stop \(sent ? "sent" : "not sent")")
        if sent {
            try? model.notifier.outbox.pushed(entry.commandID, nowMS: Date.now.unixMilliseconds)
            return true
        }
        await model.notifier.tell(
            String(localized: "Not sent yet: it goes when denrei next connects to the Mac, within 10 minutes."), opening: target)
        return false
    }

    /// How long a Stop away from the app tries to push, or waits for the channel.
    static let stopFor: Duration = .seconds(10)

    /// Whether the outbox command was written to the channel (or settled) in time.
    private func written(_ commandID: String, outbox: Outbox) async -> Bool {
        let end = ContinuousClock.now + Self.stopFor
        while ContinuousClock.now < end, !Task.isCancelled {
            guard let entry = outbox.entries.first(where: { $0.commandID == commandID }) else { return true }
            if entry.pushed != nil { return true }
            try? await Task.sleep(for: .milliseconds(200))
        }
        return false
    }

    /// Live Activities turned off: they end here too, at once. A detail level lowered applies
    /// to those shown at once.
    func preferencesChanged() {
        guard Settings.shared.notificationPrefs.liveActivitiesOn else {
            for (id, r) in records where !r.ending {
                if let activity = Activity<DenreiActivityAttributes>.activities.first(where: { $0.id == id }) {
                    Task { await activity.end(nil, dismissalPolicy: .immediate) }
                }
                endedHere(id)
            }
            return
        }
        reduceDetail()
    }

    /// At `minimal`, what an activity shows loses the directory and the tool here, before
    /// the host's next push.
    private func reduceDetail() {
        guard Settings.shared.notificationPrefs.liveActivity == "minimal" else { return }
        for activity in Activity<DenreiActivityAttributes>.activities {
            var state = activity.content.state
            guard state.dir != nil || state.tool != nil else { continue }
            state.dir = nil
            state.tool = nil
            let content = ActivityContent(state: state, staleDate: activity.content.staleDate)
            Task { await activity.update(content) }
        }
    }

    /// Paired again with a host, which forgot this device's activities: each gets a new
    /// address and command. A reference the host took isn't sent again.
    func pairedAgain(host: String) {
        for (id, var r) in records where r.host == host && !r.ending {
            if r.acked > 0, r.ref != nil { r.refTaken = true }
            r.address = nil
            r.gen = nil
            r.acked = 0
            r.commandID = nil
            r.sentAt = nil
            r.retryAt = nil
            r.tries = 0
            records[id] = r
        }
        save()
        retry()
    }

    /// The host was forgotten: its activities end.
    func forget(host: String) {
        for (id, r) in records where r.host == host {
            records[id] = nil
            if let activity = Activity<DenreiActivityAttributes>.activities.first(where: { $0.id == id }) {
                Task { await activity.end(nil, dismissalPolicy: .immediate) }
            }
        }
        save()
    }
}

/// The texts pushes name by `loc-key` (docs/spec/04-transport.md#requests): iOS looks them up
/// in this app's catalog, which keeps only what the code names, so they are named here.
enum PushTexts {
    /// The body of the Mac's push-to-start alert, for a session with a name and without.
    static func start(label: String?) -> String {
        if let label { String(localized: "\(label) needs you") } else { String(localized: "A session needs you") }
    }

    /// The gateway's fixed bodies: an alert and the Mac's answer to an internet attempt.
    static let gateway = [String(localized: "New activity"), String(localized: "Your Mac answered")]
}
