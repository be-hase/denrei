import DenreiKit
import Foundation

/// One paired Mac as the app shows it. The device core connects and reconnects; this keeps the
/// sessions, and sends commands.
@MainActor
@Observable
final class HostConnection: Identifiable {
    enum State: Equatable {
        case offline
        case connecting
        case online
        /// Waiting to try again, with the reason.
        case failed(String)
    }

    nonisolated let id: String
    /// The models of each agent's catalog, as the Mac last gave them (`loadModels`); none
    /// until then, or when it has none.
    var models: [Agent: [AgentModel]] = [:] { didSet { knows() } }
    /// The permission modes each agent takes, as `launch.models` gave them
    /// (an older Mac's are Claude Code's five and none for Codex); none until then.
    var permissionModes: [Agent: [String]] = [:] { didSet { knows() } }
    /// What an agent runs with in a directory (`path` nil: wherever) when nothing is chosen, as
    /// the Mac last said (`loadDefaults`); `.some(nil)` when it couldn't.
    var launchDefaults: [DefaultsFor: LaunchSettings?] = [:] { didSet { knows() } }
    /// The agents whose conversations the Mac resumes (`launch.start` with `resume`), as
    /// `launch.models` said; none until it was asked, and none on an older Mac.
    var resumeAgents: Set<Agent> = [] { didSet { knows() } }
    /// The most bytes of a video the Mac takes with an instruction; nil: it takes none.
    private(set) var videoBytes: Int?
    /// Counts the welcomes: a command meant for one connection's Mac isn't sent on another.
    private(set) var welcomes = 0
    /// The Mac as it was stored last.
    private(set) var host: PairedHost
    private(set) var state: State = .offline {
        didSet {
            guard state != oldValue else { return }
            knows()
            connectingSince = state == .connecting ? .now : nil
        }
    }
    /// When the try under way began, while `connecting`.
    private(set) var connectingSince: Date?
    /// The path of the channel while online.
    private(set) var path: ChannelPath? {
        didSet { if case .internet? = path {} else { through = nil } }
    }
    /// The hub's name while the channel runs through one (docs/spec/04-transport.md#through-a-hub).
    var throughHub: String? { through?.name }
    private var through: Hub?
    /// The hub of the try under way, which its progress and failure name.
    var triedHub: String? { tried?.name }
    private var tried: Hub?
    /// Why the last try failed, and the hub it went through.
    @ObservationIgnored private var failure: (error: ConnectionFailed, hub: Hub?)?

    /// The way to the Mac: the one the channel goes, or the one the last try failed on. Nil before either.
    var route: Route? {
        switch shown {
        case .online:
            return path.map { Route(hub: throughHub, over: $0 == .local ? .local : .internet, live: true, broke: nil) }
        case .failed:
            guard let failure else { return nil }
            // Which side to update stands through later failures, as in the reason below the drawing.
            // It has nothing to do with a hub that a later try went through.
            let earlier = failure.error.outdated == outdated ? nil : outdated
            let hub = earlier == nil ? failure.hub?.name : nil
            let error = earlier.map { ConnectionFailed(outdated: $0) } ?? failure.error
            let broke = error.broke(throughHub: hub != nil)
            return Route(hub: hub, over: broke.over, live: false, broke: broke.at)
        case .connecting, .offline: return nil
        }
    }
    /// How far an internet attempt has got, while `connecting` (it waits for the Mac).
    private(set) var progress: InternetProgress?
    /// What `progress` says. Through a hub, the hub is the one asked, and answers.
    var note: String? {
        if let hub = triedHub {
            return switch progress {
            case .offered?: String(localized: "Asking \(hub) over the internet…")
            case .noAnswerYet?:
                String(localized: "\(hub) didn't answer yet. It may be busy finding a way to connect. Still trying…")
            case .answered?: String(localized: "\(hub) answered. Connecting through it…")
            case nil: nil
            }
        }
        return switch progress {
        case .offered?: String(localized: "Asking the Mac over the internet…")
        case .noAnswerYet?:
            String(localized: "The Mac didn't answer yet. It may be busy finding a way to connect. Still trying…")
        case .answered?: String(localized: "The Mac answered. Connecting directly…")
        case nil: nil
        }
    }
    /// What the Mac says and what is done here, as the core in Rust makes of it.
    private let core = SessionCore()
    private(set) var sessions: [String: SessionModel] = [:]
    /// The launches of the Mac, and what was sent for them here.
    @ObservationIgnored private(set) lazy var launching = Launching(host: self)
    /// New Session, while it is open, or kept as the lock closed it.
    @ObservationIgnored var form: NewSessionForm?
    /// The Resume sheet that is open.
    @ObservationIgnored var resume: ResumeForm?
    /// What End Sessions lists.
    private(set) var ends: [EndItem] = []
    /// Its name as the user sees it: theirs for it, or its own.
    var hostName: String { host.shownName }
    /// Sending what the share extension left (`sendShared`).
    var sharing = false
    /// One that won't go: the user is told (host session, text).
    var sharedNotSent: ((String, String) -> Void)?
    /// A session's "needs you" changed (for the widget).
    var needsYouChanged: (() -> Void)?
    /// The channel caught up, or goes on after a break (`fresh` false): what waits for a channel
    /// can go.
    var caughtUpHook: ((_ fresh: Bool) -> Void)?
    /// The last try was refused in cleartext ("this device is not paired", say): shown, never
    /// acted on, with a way to forget the Mac here.
    private(set) var refused = false
    /// The last try failed because this app or denrei for Mac is too old for the other
    /// (docs/spec/05-protocol.md#versions-and-compatibility): the host's row and its sessions
    /// say which to update, until a channel is served again.
    private(set) var outdated: TooOld?
    /// `outdated` came from the Mac on the channel, not from a cleartext abort.
    private var outdatedByMac = false
    /// The device outbox: its commands for this host go out after `caught_up`, and leave it
    /// once their result is seen.
    var outbox: Outbox?
    /// A command from the outbox has its result: refused, or done with a message (a stop
    /// with nothing to stop).
    var outboxSettled: ((OutboxEntry, CommandResult) -> Void)?
    /// The device core; none in the demo, and in tests without a Mac.
    @ObservationIgnored var device: (any DeviceCalls)?

    /// The app wants the connection.
    private var wanted = false
    /// The core was told to connect, and not since that it needn't.
    private var up = false
    /// The core has a link to the Mac, which may keep a channel.
    private var linked = false
    /// What the core said last of the link while it is `up`.
    private var said: LinkState?
    /// The channel is there, and what it begins with (`welcome`, or `resumed`) comes next: the Mac
    /// shows as connected with that.
    private var arriving: LinkState?
    /// As many tries in a row failed as the core makes: it waits until it is asked again
    /// (`connectNow`), or the network changes.
    private(set) var gaveUp = false
    /// How a try failed since the Mac was last online, or since the user asked to try.
    private var missed: State?
    /// The state as it is shown: once a try failed, that it did and why, also while the Mac is tried
    /// again by itself, so that a Mac that is off doesn't change to connecting and back with each try.
    var shown: State { state == .connecting ? missed ?? state : state }
    /// Not connected, as shown.
    var away: Bool { shown != .online && shown != .connecting }
    /// The last try failed, as shown.
    var failed: Bool { if case .failed = shown { true } else { false } }
    /// Denrei for Mac's version, once it said so in this run of the app.
    private(set) var version: String?
    /// How much of the Mac is in use, asked for while its page is open.
    var usage = UsageHistory()
    /// The stops the core hasn't said to be over: until then, what it says is of before them.
    private var stopping = 0
    /// The last `stop` while it still sends the outbox: the core hasn't been told yet.
    private var drain: Drain?
    /// The links up to this number were of an earlier pairing with the Mac.
    private let earlierLinks: Int64
    /// Commands waiting for their result, by id.
    private var pending: [String: Pending] = [:]
    /// Those given up, with why, while the core had yet to say whether they went.
    private var undecided: [String: (command: Pending, error: any Error)] = [:]
    /// Between `welcome` and `caught_up`: events are history and don't change state.
    private var replaying = false
    /// Online, and past the replay: what the sessions show is current.
    var caughtUp: Bool { state == .online && !replaying }
    /// The last send, so commands reach the channel in the order they were made.
    private var lastSend: Task<Void, Never>?

    /// How long a command waits for its result.
    private static let resultTimeout: Duration = .seconds(30)
    /// How long a closing channel may take to send the outbox and read its results.
    private static let drainTime: Duration = .seconds(5)
    /// How long the core may take to say whether a command given up went: it is taken to have gone
    /// after that, as it may have run.
    private static let decisionTime: Duration = .seconds(2)
    private var flushing = false
    /// The outbox changed during a flush: another one follows.
    private var flushAgain = false
    /// A launch this device started from a session's screen (`/clear`): the Mac's screen
    /// opens it, in place of that session.
    var openLaunch: String?
    #if DEBUG
    /// Answers commands in place of a Mac (Demo.swift).
    var demoAnswer: ((Command.Op) -> CommandResult?)?
    /// Takes what goes out in place of a channel, as JSON: a result comes as any message (tests).
    var demoChannel: ((Data) -> Void)?
    #endif

    /// What is written and not sent, across restarts of the app; none in the demo, and in most tests.
    @ObservationIgnored let drafts: KeptDrafts?

    init(host: PairedHost, device: (any DeviceCalls)? = nil, earlierLinks: Int64 = 0, drafts: KeptDrafts? = nil) {
        id = host.id.text
        self.host = host
        self.device = device
        self.earlierLinks = earlierLinks
        self.drafts = drafts
        launching.restore()
    }

    /// Sessions in display order: most recent first within each section, then by id, so
    /// that sessions with the same time (none seen yet, or running) keep their places.
    func sessions(in section: SessionSection) -> [SessionModel] {
        sessions.values
            .filter { $0.section == section }
            .sorted { ($0.placedAt, $1.id) > ($1.placedAt, $0.id) }
    }

    var needsAttention: Int {
        sessions.values.count { $0.section == .needsYou }
    }

    /// The Mac isn't paired any more, or anew with another connection: the sessions of this one
    /// go once no screen shows them.
    func forgotten() { sessions = [:] }

    /// When any of its sessions was last active.
    var lastActivity: Date { sessions.values.map(\.lastActivity).max() ?? .distantPast }

    /// A launch has no answer yet, or was refused and that wasn't read: New Session tells, also offline.
    var hasLaunchToTell: Bool { unansweredLaunch != nil || settledLaunch?.refusal != nil }
    var takesNewSession: Bool { state == .online || hasLaunchToTell }

    // MARK: Lifecycle

    /// A Mac this one is reached through.
    private struct Hub {
        let id: String
        var name: String
    }

    /// How the link to the Mac is, as the core says it (`daemon/crates/denrei-device/src/link.rs`).
    private struct LinkState: Decodable {
        enum Kind: String, Decodable { case connecting, online, failed, offline }

        let kind: Kind
        /// The channel lost its transport and is kept: what was asked on it may still be answered.
        let kept: Bool
        /// It failed too often in a row to be tried again unasked.
        let gaveUp: Bool
        /// The hub the try, or the channel, goes through.
        let hub: Hub?
        let progress: InternetProgress?
        let error: ConnectionFailed?
        let path: ChannelPath?

        init(from decoder: any Decoder) throws {
            let o = try CoreObject(decoder)
            kind = try o("state")
            kept = try o.on("kept")
            gaveUp = try o.on("gave_up")
            hub = try (o.some("hub") as String?).map { try Hub(id: o.some("hub_id") ?? "", name: $0) }
            progress = try o.some("progress")
            error = try (o.some("error") as JSONValue?).map(ConnectionFailed.init)
            path = switch try o.some("path") as String? {
            case "local": .local
            case "internet": .internet(try o.some("pair") ?? "")
            default: nil
            }
        }
    }

    /// Connects, and again when the channel is lost, until `stop()`. After a few tries in a row that
    /// failed, only once asked to (`gaveUp`).
    func start() {
        guard !wanted, device != nil else { return }
        wanted = true
        gaveUp = false
        state = .connecting
        guard up else { return connect() }
        // The last stop still sends the outbox: the connection goes on in its place.
        drain = nil
        guard let said else { return }
        follow(said)
        if said.kind == .online { goOn() }
    }

    private func connect() {
        up = true
        linked = true
        device?.call("connect", ["host": id])
    }

    /// The Mac may be found on the local network, and isn't connected there.
    var looksAround: Bool { wanted && !gaveUp && !(state == .online && path == .local) }

    /// The user asked to connect: one waiting to try again (or that stopped trying) tries
    /// now.
    func connectNow() {
        missed = nil
        guard wanted else { return start() }
        if state != .online, state != .connecting { connect() }
    }

    /// Closes the connection (the app went to the background, or the host was removed). The
    /// task ends once the channel closed. `sendOutbox`: what waits in the outbox goes first, and
    /// its results are read, within the time left. `keep`: the channel lets its transport go
    /// instead, and is kept to be resumed on the next start, unless one has begun meanwhile.
    @discardableResult
    func stop(sendOutbox: Bool = false, keep: Bool = false) -> Task<Void, Never>? {
        wanted = false
        gaveUp = false
        missed = nil
        lastSend = nil
        arriving = nil
        failPending(ConnectionFailed.closed)
        state = .offline
        path = nil
        progress = nil
        if let drain {
            // One that doesn't keep the channel overrules it.
            if !keep { drain.keep = false }
            return drain.task
        }
        if up, sendOutbox, said?.kind == .online, let outbox, !due(outbox).isEmpty {
            let drain = Drain(keep: keep)
            self.drain = drain
            let task = Task { await run(drain, outbox) }
            drain.task = task
            return task
        }
        // Nothing to let go, nor a kept channel to close.
        guard up || linked && !keep else { return nil }
        disconnect(keep: keep)
        return Task { await stopped() }
    }

    /// The core let the link go (the Mac was forgotten, or paired again): nothing more to tell it.
    func left() {
        up = false
        linked = false
        said = nil
        stopping = 0
        drain = nil
        stop()
    }

    private func disconnect(keep: Bool) {
        up = false
        said = nil
        stopping += 1
        device?.call("disconnect", ["host": id, "keep": keep])
    }

    /// Waits, for a while, until the core says that the stops are over.
    private func stopped() async {
        let end = ContinuousClock.now + Self.drainTime
        while stopping > 0, ContinuousClock.now < end {
            do { try await Task.sleep(for: .milliseconds(10)) } catch { return }
        }
    }

    /// A stop that sends the outbox first.
    private final class Drain {
        var keep: Bool
        var task: Task<Void, Never>?

        init(keep: Bool) { self.keep = keep }
    }

    private func run(_ drain: Drain, _ outbox: Outbox) async {
        let end = ContinuousClock.now + Self.drainTime
        // Commands still waiting in the outbox (a share behind another send, say) go too, each as
        // the outbox has it when its turn comes, and any added meanwhile; their results are read
        // until the channel closes.
        var sent: Set<String> = []
        while self.drain === drain, said?.kind == .online, ContinuousClock.now < end {
            let due = due(outbox)
            if due.isEmpty { break }
            for entry in due where sent.insert(entry.commandID).inserted { hand(entry.json, as: entry.commandID) }
            try? await Task.sleep(for: .milliseconds(100))
        }
        // Started again meanwhile: the connection goes on.
        guard self.drain === drain else { return }
        self.drain = nil
        disconnect(keep: drain.keep)
        await stopped()
    }

    /// The outbox's commands for this Mac that it still takes.
    private func due(_ outbox: Outbox) -> [OutboxEntry] {
        outbox.entries(host: id).filter { !$0.stale(nowMS: Date.now.unixMilliseconds) }
    }

    /// What the core says of this Mac: `link` is the number of the link that says it, 0 for none.
    func heard(link: Int64, _ kind: String, _ json: Data) {
        guard link == 0 || link > earlierLinks else { return }
        switch kind {
        case "state":
            guard let now = try? JSONDecoder().decode(LinkState.self, from: json) else {
                Log.shared.add("host \(id.prefix(6)): the core said something of the link that can't be read")
                return
            }
            changed(now)
        case "welcome", "msg": handle(json)
        case "resumed": if arriving != nil { goOn() }
        case "sent":
            guard let id = Self.about(json)?.id else { return }
            if let command = pending[id] { command.went() } else if !decide(id, went: true) { pushed(id) }
        case "not_sent":
            guard let (id, error) = Self.about(json) else { return }
            guard let command = pending[id] else {
                decide(id, went: false)
                return
            }
            command.notSent = error
            command.handed = false
            command.wake()
        default: break
        }
    }

    private static func about(_ json: Data) -> (id: String, error: ConnectionFailed)? {
        guard case .object(let o)? = try? JSONDecoder().decode(JSONValue.self, from: json), case .string(let id)? = o["id"] else { return nil }
        return (id, o["error"].map(ConnectionFailed.init) ?? .notConnected)
    }

    private func changed(_ now: LinkState) {
        if stopping > 0 {
            if now.kind == .offline { stopping -= 1 }
            return
        }
        guard up else { return }
        said = now
        // Still sending the outbox: it shows as stopped.
        if wanted { follow(now) }
    }

    private func follow(_ now: LinkState) {
        switch now.kind {
        case .online:
            // Moved to another path while it is up.
            if state == .online { show(now) } else { arriving = now }
        case .connecting:
            arriving = nil
            gaveUp = false
            tried = now.hub
            path = nil
            progress = now.progress
            state = .connecting
        case .failed:
            arriving = nil
            gaveUp = now.gaveUp
            let error = now.error ?? .disconnected
            // Not for one that says which side to update: forgetting the Mac wouldn't help.
            refused = error.refused && error.outdated == nil
            if error.code == "outdated" {
                // The Mac's own word: kept through later failures, until a welcome.
                outdatedByMac = true
                outdated = error.outdated
            } else if !outdatedByMac {
                // A cleartext abort that says so is shown until the next try, and never
                // replaces the Mac's own word.
                outdated = error.outdated
            }
            tried = now.hub
            path = nil
            progress = nil
            if !now.kept { failPending(error) }
            failure = (error, now.hub)
            state = .failed(explain(error, now.hub))
            missed = state
            if error.code == "pair_again" {
                // Nothing to look for: the core stopped trying.
                wanted = false
                up = false
            }
        case .offline:
            // The core stopped of itself.
            stop()
        }
    }

    /// The channel is there, and what it begins with came.
    private func arrive() {
        guard let now = arriving else { return }
        arriving = nil
        show(now)
        progress = nil
        missed = nil
        state = .online
    }

    private func show(_ now: LinkState) {
        path = now.path
        if case .internet? = now.path { through = now.hub }
    }

    /// A channel that was kept goes on.
    private func goOn() {
        arrive()
        if !replaying { resumed() }
    }

    /// What `caught_up` starts that a resumed channel goes on with: uploads and the outbox
    /// go out again.
    private func resumed() {
        for model in sessions.values { model.images.resume(to: self) }
        form?.images.resume(to: self)
        flushOutbox()
        // Shares, as after `caught_up`.
        caughtUpHook?(false)
    }

    /// What to update when one side is too old for the other: this app, or denrei for Mac on
    /// this host.
    func update(_ side: TooOld) -> String {
        switch side {
        case .app: String(localized: "Update Denrei on this iPhone.")
        case .mac: String(localized: "Update Denrei for Mac on \(hostName).")
        }
    }

    /// Why connecting failed, for the host list. A refusal arrives before the host is
    /// authenticated, so it is shown, never acted on: the device keeps trying.
    private func explain(_ error: ConnectionFailed, _ hub: Hub?) -> String {
        error.words(for: .connect(mac: hostName, hub: hub?.name)).text
    }

    /// What of a message says who it is for: the rest of a session's is the core's to read.
    private struct Envelope: Decodable {
        let t: String
        let s: String?
        let kind: String?
        /// Of an answered approval.
        let n: Int64?
        let decision: String?

        /// The Mac's own word to this app, beside what the core makes of it.
        var toApp: Bool { ["welcome", "result"].contains(t) }

        init(from decoder: any Decoder) throws {
            let o = try CoreObject(decoder)
            t = try o("t")
            s = try? o.some("s")
            kind = try? o.some("kind")
            n = try? o.some("n")
            decision = try? o.some("decision")
        }
    }

    private func handle(_ data: Data) {
        guard let envelope = try? JSONDecoder().decode(Envelope.self, from: data),
              let message = envelope.toApp ? try? ServerMessage(json: data) : .unknown(type: envelope.t) else {
            Log.shared.add("host \(id.prefix(6)): undecodable message")
            return
        }
        if case .welcome(let w) = message {
            // A new channel: the results still to come on the last one are lost with it.
            failPending(ConnectionFailed.disconnected)
            welcomed(w)
        }
        let s = envelope.t == "event" ? envelope.s.flatMap { $0.isEmpty ? nil : $0 } : nil
        // Before: a session new here that needs you changes the widget too.
        let needed = s.flatMap { sessions[$0] }.map { $0.section == .needsYou }
        if envelope.t != "result" { take(core.said(data, images: s.flatMap { sessions[$0] }?.images.chips ?? [])) }
        switch envelope.t {
        case "event":
            guard let s else { return }
            guard let model = sessions[s] else { return }
            if envelope.kind == "approval.resolved", let n = envelope.n, let decision = envelope.decision {
                model.resolved(n, Decision(rawValue: decision))
            }
            if !replaying, (model.section == .needsYou) != needed { needsYouChanged?() }
        case "caught_up":
            replaying = false
            // Uploads cut off by the connection go on, also of drafts not shown now.
            for model in sessions.values { model.images.resume(to: self) }
            form?.images.resume(to: self)
            caughtUpHook?(true)
            flushOutbox()
        default: break
        }
        if case .result(let r) = message {
            guard let id = r.id, let command = pending.removeValue(forKey: id) else {
                // It ran, so it went.
                if let id = r.id { decide(id, went: true) }
                return late(r)
            }
            command.waiter.resume(returning: r)
            command.wake()
        }
    }

    /// The connection is up, and what the Mac says of itself.
    private func welcomed(_ w: Welcome) {
        welcomes += 1
        replaying = true
        refused = false
        outdated = nil
        outdatedByMac = false
        version = w.host.version.isEmpty ? nil : w.host.version
        videoBytes = w.host.videoBytes
        arrive()
        #if DEBUG
        if device == nil {
            host.name = w.host.name
            _ = host.update(localOnly: !w.host.internet)
            _ = host.update(hub: w.host.hub)
            _ = host.update(notifies: w.host.notify, hubNotifies: w.host.hubNotify)
            _ = host.update(addresses: w.host.addrs)
            state = .online
        }
        #endif
    }

    /// A result no one waits for any more: the unanswered launch's, or that of an outbox command
    /// whose wait ended, which it names by `command_id`.
    private func late(_ r: CommandResult) {
        if unansweredLaunch != nil { launching.late(r) }
        if let id = r.id ?? (r.commandID.isEmpty ? nil : r.commandID) { settled(id, r) }
    }

    // MARK: The core

    /// Has it do `what` in session `s`, and shows what changed. Its answer.
    func did<Answer: Decodable>(_ s: String, _ what: CoreCall) -> Answer? { take(core.did(s, what)) }

    /// ...or about the Mac's launches.
    func did(launches what: CoreCall) { take(core.did(launches: what)) }

    /// ...or in New Session, which has `images`.
    func did<Answer: Decodable>(form: Int64, images: [ImageChip], _ what: CoreCall) -> Answer? {
        launching.lend(images)
        return take(core.did(form: form, images: images, what))
    }

    /// ...or in the Resume sheet.
    func did<Answer: Decodable>(resume form: Int64, _ what: CoreCall) -> Answer? { take(core.did(resume: form, what)) }

    /// New Session is done with, or the Resume sheet.
    func closed(_ form: NewSessionForm) { if self.form === form { self.form = nil } }
    func closed(_ form: ResumeForm) { if resume === form { resume = nil } }

    /// Tells it what it goes by beside the Mac's messages.
    private func knows() {
        let catalogs = models.map { agent, models in
            (agent.rawValue, CoreFields(["models": models, "modes": permissionModes[agent] ?? []]).inJSON)
        }
        take(core.knows([
            "online": state == .online,
            "resumes": resumeAgents.map(\.rawValue),
            "catalogs": JSONValue.object(Dictionary(catalogs, uniquingKeysWith: { a, _ in a })),
            "defaults": launchDefaults.map { of, runs in
                CoreFields(["agent": of.agent.rawValue, "path": of.path, "runs": runs]).inJSON
            },
        ]))
    }

    /// Shows what changed; the answer that came with it. Right as something begins to change, SwiftUI
    /// may draw what waits to be drawn, and what a view does then may ask the core again: what comes of
    /// that is shown after this, as it counts from it.
    @discardableResult
    private func take<Answer>(_ said: CoreAnswer<Answer>?) -> Answer? {
        guard let said else { return nil }
        toShow.append { [unowned self] in show(said) }
        if toShow.count == 1 {
            while let next = toShow.first {
                next()
                toShow.removeFirst()
            }
        }
        return said.answer
    }

    @ObservationIgnored private var toShow: [() -> Void] = []

    /// Shows what changed, of a session new here too.
    private func show<Answer>(_ said: CoreAnswer<Answer>) {
        if let launches = said.launches { launching.take(launches) }
        for change in said.changes {
            let model: SessionModel
            if let known = sessions[change.s] {
                model = known
            } else if let summary = change.summary {
                model = SessionModel(summary: summary, host: self)
                sessions[change.s] = model
            } else {
                continue
            }
            let open = model.summary.status != .closed
            model.take(change)
            if open, model.summary.status == .closed { closed(model) }
        }
        if let form = said.form { self.form?.take(form) }
        if let resume = said.resume { self.resume?.take(resume) }
        if let ends = said.ends { self.ends = EndItem.sorted(ends) }
        if let written = said.drafts { drafts?.keep(written) }
        launching.letGo()
    }

    // MARK: Host details

    /// The core stored new details of the Mac.
    func stored(_ host: PairedHost) {
        let before = hostName
        self.host = host
        if hostName != before { explainAgain() }
    }

    /// The Mac `id` is called `name` now: it may be the hub this one is reached through.
    func renamed(_ id: String, to name: String) {
        if through?.id == id { through?.name = name }
        if tried?.id == id { tried?.name = name }
        guard failure?.hub?.id == id else { return }
        failure?.hub?.name = name
        explainAgain()
    }

    /// Why the last try failed, with the names as they are now.
    private func explainAgain() {
        guard let failure else { return }
        let now = State.failed(explain(failure.error, failure.hub))
        if case .failed = state { state = now }
        if case .failed? = missed { missed = now }
    }

    /// The user's name for the Mac, on this device only; an empty one brings its own back. False
    /// if it can't be stored.
    @discardableResult
    func rename(_ name: String) -> Bool {
        #if DEBUG
        if device == nil { host.alias = name.isEmpty ? nil : name }
        #endif
        return keep("rename", ["name": name])
    }

    /// Turns reaching this Mac through a hub on or off (the row's **Reach Through**). The
    /// channel up now stays; the next try follows the switch. False if it can't be stored.
    @discardableResult
    func setHubLink(on: Bool) -> Bool {
        guard host.hubLinkOff == on else { return true }
        guard keep("hub_link", ["on": on]) else { return false }
        host.hubLinkOff = !on
        return true
    }

    /// Keeps which notifications the user wants of this Mac. False if it can't be stored.
    @discardableResult
    func setNotify(on groups: Set<NotifyGroup>) -> Bool {
        guard host.notifyOn != groups else { return true }
        guard keep("notify", ["on": groups.inOrder.map(\.rawValue)]) else { return false }
        host.notifyOn = groups
        return true
    }

    /// The Mac took what it was told of them.
    func toldNotify(_ groups: Set<NotifyGroup>) {
        guard host.notifyTold != groups, keep("notify", ["told": groups.inOrder.map(\.rawValue)]) else { return }
        host.notifyTold = groups
    }

    /// The core stores what the user chose, or did.
    private func keep(_ what: String, _ fields: CoreFields) -> Bool {
        guard let device else { return true }
        var fields = fields
        fields["host"] = id
        if device.call(what, fields) == .bool(true) { return true }
        Log.shared.add("host \(id.prefix(6)): cannot store its new details")
        return false
    }

    // MARK: Outbox

    /// Sends the outbox's commands for this host, in order, each with its own command id:
    /// the host runs a command once, however it arrives. Those older than the host takes
    /// wait for the user to send them again or discard them.
    func flushOutbox() {
        guard let outbox, state == .online else { return }
        guard !flushing else {
            flushAgain = true
            return
        }
        let due = due(outbox).map(\.commandID)
        guard !due.isEmpty else { return }
        flushing = true
        flushAgain = false
        Task { [weak self] in
            for commandID in due {
                guard let self else { return }
                // As the outbox has it when its turn comes: discarded, settled, gone stale or
                // sent again meanwhile.
                let current: @MainActor () -> Data? = {
                    self.due(outbox).first { $0.commandID == commandID }?.json
                }
                do {
                    settled(commandID, try await send(json: current, id: commandID, went: { self.pushed(commandID) }))
                } catch is Skipped {
                    continue
                } catch let failed as ConnectionFailed where failed == .tooLarge {
                    // No channel takes it: it is taken out, and the user told, so it doesn't
                    // hold up the rest.
                    settled(commandID, CommandResult(
                        commandID: commandID, ok: false, code: "too_large", message: nil))
                    continue
                } catch {
                    // The channel ended, or no result came: the rest wait for the next flush.
                    Log.shared.add("host \(id.prefix(6)): outbox not sent: \(error)")
                    break
                }
            }
            guard let self else { return }
            flushing = false
            if flushAgain {
                flushAgain = false
                flushOutbox()
            }
        }
    }

    /// An outbox command went: from now on it may have run (sent, not confirmed).
    private func pushed(_ commandID: String) {
        guard let outbox, let entry = outbox.entries.first(where: { $0.commandID == commandID }), entry.pushed == nil else { return }
        try? outbox.pushed(commandID, nowMS: Date.now.unixMilliseconds)
    }

    /// An outbox command that wasn't there any more when its turn came.
    private struct Skipped: Error {}
    /// A command not sent because it was no longer allowed when its turn came.
    struct NotSent: Error {}

    /// A command from the outbox has its result.
    private func settled(_ commandID: String, _ result: CommandResult) {
        guard let outbox, let entry = outbox.entries.first(where: { $0.commandID == commandID }) else { return }
        do {
            _ = try outbox.remove(commandID)
        } catch {
            // Sent again later, it gets this result again: the user is told now all the same.
            Log.shared.add("host \(id.prefix(6)): cannot take \(entry.summary) out of the outbox: \(error)")
        }
        if result.ok {
            Log.shared.add("host \(id.prefix(6)): \(entry.summary) done")
            if result.message != nil { outboxSettled?(entry, result) }
        } else {
            Log.shared.add("host \(id.prefix(6)): \(entry.summary) refused (\(result.code ?? "error"))")
            outboxSettled?(entry, result)
        }
    }

    /// A session that closed: the images it showed leave this device's cache (shown again,
    /// they come from the Mac while it keeps them).
    private func closed(_ model: SessionModel) {
        let ids = model.imageIDs
        guard !ids.isEmpty else { return }
        Task { [host = host.id] in
            for id in ids { await ImageCache.shared.evict(id, host: host) }
        }
    }

    // MARK: Commands

    struct CommandFailed: Error, CustomStringConvertible {
        var code: String?
        var message: MacText?
        /// What the refusal says besides (`bad_offset`'s `received`).
        var data: JSONValue? = nil
        /// For the log. What the user is told is its `words`.
        var description: String { message?.english ?? code ?? "refused" }
    }

    /// Sends a command and waits for its result; throws when it fails or the connection ends.
    /// A retry with the same `commandID` gets the same result, and isn't run again.
    /// `allowed` is asked when its turn has come, and again while it waits for room on the
    /// channel: without it, nothing is sent (`NotSent`). `handedOff` is called once it went: a
    /// command that failed without it was never sent.
    @discardableResult
    func send(
        _ op: Command.Op, commandID: String = UUIDv7.make(), sentAt: Date = .now,
        handedOff: @escaping @MainActor () -> Void = {}, allowed: @escaping @MainActor () -> Bool = { true }
    ) async throws -> CommandResult {
        #if DEBUG
        if let result = demoAnswer?(op) {
            guard result.ok else { throw CommandFailed(code: result.code, message: result.message, data: result.data) }
            return result
        }
        #endif
        let command = Command(op, commandID: commandID, sentAt: sentAt)
        let json = try JSONEncoder().encode(command)
        let result: CommandResult
        do {
            result = try await send(json: { allowed() ? json : nil }, id: command.id ?? command.commandID, goes: {
                if case .launchStart = op { self.launching.sending(attempt: command.id ?? "", commandID: commandID) }
            }, went: handedOff)
        } catch is Skipped {
            throw NotSent()
        }
        guard result.ok else { throw CommandFailed(code: result.code, message: result.message, data: result.data) }
        return result
    }

    /// A command waiting for its result.
    private final class Pending {
        let waiter: CheckedContinuation<CommandResult, any Error>
        /// Called once it went.
        private let whenGone: @MainActor () -> Void
        private(set) var sent = false
        /// The core has it, and hasn't said yet whether it went.
        var handed = false
        /// Why the core didn't send it.
        var notSent: ConnectionFailed?
        private var waiting: CheckedContinuation<Void, Never>?

        init(_ waiter: CheckedContinuation<CommandResult, any Error>, went: @escaping @MainActor () -> Void) {
            self.waiter = waiter
            whenGone = went
        }

        func went() {
            guard !sent else { return }
            sent = true
            handed = false
            whenGone()
            wake()
        }

        func wake() {
            waiting?.resume()
            waiting = nil
        }

        /// Waits until something changes of it, or for a moment.
        func pause(_ time: Duration = .milliseconds(100)) async {
            await withCheckedContinuation { c in
                waiting = c
                Task {
                    try? await Task.sleep(for: time)
                    wake()
                }
            }
        }
    }

    /// Sends a command as JSON, whose `id` is `id`, and waits for its result, ok or not. The
    /// JSON is taken when the command's turn comes, and is to stay the same while it waits for
    /// room on the channel; otherwise nothing is sent (`Skipped`). `goes` is called before the
    /// core gets it, and `went` once it is on its way.
    private func send(
        json: @escaping @MainActor () -> Data?, id: String, goes: @escaping @MainActor () -> Void = {},
        went: @escaping @MainActor () -> Void
    ) async throws -> CommandResult {
        guard state == .online else { throw ConnectionFailed.notConnected }
        #if DEBUG
        if let demoChannel {
            return try await withCheckedThrowingContinuation { c in
                guard let data = json() else { return c.resume(throwing: Skipped()) }
                goes()
                let command = Pending(c, went: went)
                pending[id] = command
                command.went()
                demoChannel(data)
            }
        }
        #endif
        guard device != nil else { throw ConnectionFailed.notConnected }
        return try await withCheckedThrowingContinuation { c in
            let command = Pending(c, went: went)
            pending[id] = command
            // After the previous command, so a Stop never overtakes an instruction sent before it.
            let previous = lastSend
            lastSend = Task {
                await previous?.value
                await hand(command, id: id, json: json, goes: goes)
            }
            Task {
                try? await Task.sleep(for: Self.resultTimeout)
                // Still waiting for room on the channel: it doesn't go out after all.
                give(up: command, id: id, ConnectionFailed.timeout)
            }
        }
    }

    private func hand(_ json: Data, as id: String) {
        device?.call("send", ["host": self.id, "id": id, "json": String(decoding: json, as: UTF8.self)])
    }

    /// Hands a command to the core once there is a channel, and waits until it went.
    private func hand(_ command: Pending, id: String, json: () -> Data?, goes: () -> Void) async {
        while pending[id] === command {
            // While the channel is kept, it waits for the next transport.
            guard said?.kind == .online else {
                await command.pause()
                continue
            }
            guard let data = json() else { return give(up: command, id: id, Skipped()) }
            goes()
            command.notSent = nil
            command.handed = true
            hand(data, as: id)
            var takenBack = false
            while pending[id] === command, !command.sent, command.notSent == nil {
                // Once it is no longer allowed, it is taken back at once.
                await command.pause(.milliseconds(20))
                if !takenBack, pending[id] === command, !command.sent, command.notSent == nil, json() != data {
                    takenBack = true
                    device?.call("cancel", ["host": self.id, "id": id])
                }
            }
            guard !command.sent, let why = command.notSent else { return }
            switch why.code {
            case "cancelled": return give(up: command, id: id, Skipped())
            // The transport went before it did: how the link is now is said next.
            case "not_connected": await command.pause()
            default: return give(up: command, id: id, why)
            }
        }
    }

    /// Fails a command that still waits, and takes it back if it hasn't gone.
    private func give(up command: Pending, id: String, _ error: any Error) {
        guard pending[id] === command else { return }
        pending[id] = nil
        fail(command, id: id, error)
    }

    private func fail(_ command: Pending, id: String, _ error: any Error) {
        command.wake()
        guard command.handed else { return command.waiter.resume(throwing: error) }
        // It may have gone, and run: the core says which, unless it was too late to take it back.
        decide(id, went: true)
        undecided[id] = (command, error)
        device?.call("cancel", ["host": self.id, "id": id])
        Task {
            try? await Task.sleep(for: Self.decisionTime)
            if undecided[id]?.command === command { decide(id, went: true) }
        }
    }

    /// Fails a command given up while the core had it, now that it is known whether it went. False
    /// for none.
    @discardableResult
    private func decide(_ id: String, went: Bool) -> Bool {
        guard let (command, error) = undecided.removeValue(forKey: id) else { return false }
        if went { command.went() }
        command.waiter.resume(throwing: error)
        return true
    }

    private func failPending(_ error: any Error) {
        let waiting = pending
        pending = [:]
        for (id, command) in waiting { fail(command, id: id, error) }
    }
}

#if DEBUG
extension HostConnection {
    /// Shows `messages` as if a Mac had sent them, with no connection (Demo.swift).
    func demo(_ messages: [Data] = [], path: ChannelPath? = nil, failed: ConnectionFailed? = nil, hub: String? = nil) {
        for message in messages { handle(message) }
        self.path = path
        if let failed {
            tried = hub.map { Hub(id: $0, name: $0) }
            failure = (failed, tried)
            state = .failed(explain(failed, tried))
        }
    }

    /// Shows a try under way for `seconds`, as far as `progress` (none: still looking for the
    /// Mac), through `hub` when given (Demo.swift).
    func demo(connecting progress: InternetProgress?, for seconds: TimeInterval, hub: String? = nil) {
        state = .connecting
        connectingSince = .now - seconds
        self.progress = progress
        tried = hub.map { Hub(id: $0, name: $0) }
    }

    /// Shows a failed try because `side` is too old (Demo.swift).
    func demo(outdated side: TooOld) {
        outdated = side
        failure = (ConnectionFailed(outdated: side), nil)
        state = .failed(update(side))
    }

    /// Shows the channel running through `hub` (Demo.swift).
    func demo(throughHub hub: String) {
        path = .internet("relay")
        through = Hub(id: hub, name: hub)
    }

    /// The channel is gone, and with it the answers still to come (tests).
    func demoDisconnected() {
        state = .offline
        path = nil
        failPending(ConnectionFailed.closed)
    }

    /// Shows the Mac not connected, with what its `welcome`s said kept (Demo.swift).
    func demoOffline() {
        state = .offline
        path = nil
    }
}
#endif

/// The way from this device to a Mac, as it is drawn.
struct Route: Equatable {
    /// The Mac it goes through: over the internet to that one, and on over its local network.
    let hub: String?
    /// What it goes over up to the first Mac; nil when a failure doesn't say.
    let over: Broke.Network?
    /// The channel is there.
    let live: Bool
    /// Where it failed; nil when that isn't known either.
    let broke: Broke.Place?
}

/// The way a channel goes.
enum ChannelPath: Equatable {
    case local
    /// With the pair of addresses it runs on.
    case internet(String)
}

/// How far an internet attempt has got, as the device core says it.
enum InternetProgress: String, Decodable, Equatable {
    case offered
    /// The Mac didn't answer the first offers.
    case noAnswerYet = "no_answer_yet"
    case answered
}
