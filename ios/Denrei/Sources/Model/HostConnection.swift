import DenreiKit
import Foundation
import Synchronization

/// The live connection to one paired Mac: connects while the app is in the foreground,
/// keeps the sessions, and sends commands.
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
    /// The New session form's first prompt and images when the lock closed it: given back
    /// when it opens again.
    var launchDraft: LaunchForm?
    /// The models of each agent's catalog, as the Mac last gave them (`loadModels`); none
    /// until then, or when it has none.
    var models: [Agent: [AgentModel]] = [:]
    /// The permission modes each agent takes, as `launch.models` gave them
    /// (`LaunchSettings.permissionModes`: an older Mac's are Claude Code's five and none for
    /// Codex); none until then.
    var permissionModes: [Agent: [String]] = [:]
    /// What an agent runs with in a directory (`path` nil: wherever) when nothing is chosen, as
    /// the Mac last said (`loadDefaults`); `.some(nil)` when it couldn't.
    var launchDefaults: [DefaultsFor: LaunchSettings?] = [:]
    /// The agents whose conversations the Mac resumes (`launch.start` with `resume`), as
    /// `launch.models` said; none until it was asked, and none on an older Mac.
    var resumeAgents: Set<Agent> = []
    /// The titles of past conversations as the Mac last listed them (`history`) on this
    /// connection, by the id of the session each would be, for those that aren't sessions here.
    var conversationTitles: [String: String] = [:]
    /// Counts the welcomes: a command meant for one connection's Mac isn't sent on another.
    private(set) var welcomes = 0
    /// The Mac answers side questions, as its last `welcome` said (`SideChat`).
    private var sideChat = false
    /// It can take an instruction out of its queue (`Welcome.Host.promptCancel`).
    private var promptCancel = false
    private(set) var host: PairedHost
    /// `host` as last stored (or as given), which a change that can't be stored reverts to.
    private var storedHost: PairedHost
    private(set) var state: State = .offline {
        didSet {
            guard state != oldValue else { return }
            connectingSince = state == .connecting ? .now : nil
        }
    }
    /// When the try under way began, while `connecting`.
    private(set) var connectingSince: Date?
    /// The path of the channel while online.
    private(set) var path: ChannelPath? {
        didSet { if case .internet? = path {} else { throughHub = nil } }
    }
    /// The hub's name while the channel runs through one (docs/spec/04-transport.md#through-a-hub).
    private(set) var throughHub: String?
    /// The hub of the try under way, which its progress and failure name.
    private(set) var triedHub: String?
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
    private(set) var sessions: [String: SessionModel] = [:]
    /// Launches from devices, by id: those the welcome listed (starting, or bound to an
    /// active session) and every one updated since.
    private(set) var launches: [String: Launch] = [:]
    /// The active launches the last welcome listed, and those this device started since:
    /// a replayed event can't make another one active again.
    private var welcomedLaunches: Set<String> = []
    private var startedSinceWelcome: Set<String> = []
    /// Host-wide notices of the last day, until dismissed.
    private(set) var hostNotices: [HostNotice] = []
    /// Those dismissed (the latest 100), so a replay doesn't bring them back.
    private var dismissedNotices: [Int64] = [] {
        didSet { UserDefaults.standard.set(dismissedNotices, forKey: "hostNoticesDismissed." + id) }
    }
    /// Launches this device started that failed, until their reason was seen (`LaunchView`).
    var unseenFailures: Set<String> { Set(unseenFailureRecords.keys) }
    /// What they showed, kept across restarts of the app (also one offline).
    /// The latest `keptUnseen`, written in order off the main actor.
    private var unseenFailureRecords: [String: UnseenFailure] = [:] {
        didSet {
            if unseenFailureRecords.count > Self.keptUnseen {
                let oldest = unseenFailureRecords.values.sorted { ($0.at ?? .distantPast) < ($1.at ?? .distantPast) }
                for failure in oldest.prefix(unseenFailureRecords.count - Self.keptUnseen) {
                    unseenFailureRecords[failure.id] = nil
                }
            }
            let records = Array(unseenFailureRecords.values)
            let key = UnseenFailure.key(host: id)
            Self.storing.async { [UnseenFailure].store(records, key) }
        }
    }
    private static let keptUnseen = 20
    /// Writes what is kept, in order, off the main actor.
    private static let storing = DispatchQueue(label: "denrei.launch-store")
    /// The launches this device started (the latest 100), across restarts of the app.
    private var startedHere: [String] = [] {
        didSet { UserDefaults.standard.set(startedHere, forKey: "launchesStartedHere." + id) }
    }
    /// Failures of those whose reason was seen or dismissed (the latest 100).
    private var seenFailures: [String] = [] {
        didSet { UserDefaults.standard.set(seenFailures, forKey: "launchFailuresSeen." + id) }
    }
    private func unseenHere(_ id: String) -> Bool { startedHere.contains(id) && !seenFailures.contains(id) }
    /// Launches shown ended or failed only because nothing said otherwise: what the Mac says
    /// of them later (a welcome, an event) is taken over it.
    private var inferred: Set<String> = []
    /// When ended launches were first seen ended, in order, to keep only the latest
    /// (`trimLaunches`).
    private(set) var endedOrder: [String: Int] = [:]
    private var endedCount = 0
    /// Ended launches kept beyond those still in use.
    private static let keptEnded = 50
    /// Request ids of launch attempts, by their command id: a late result may name either.
    private var launchAttempts: [String: String] = [:]
    /// Launches whose stop failed (`launch.stop_failed`), until one is told to have worked
    /// (`launch.stopped`): End tries again.
    private(set) var stopFailures: Set<String> = []
    /// The command ids of the launches this device sent (the latest 20), across restarts of
    /// the app: a launch naming one is this device's, even if its answer never came.
    private var sentLaunches: [String] = [] {
        didSet { UserDefaults.standard.set(sentLaunches, forKey: "launchCommandsSent." + id) }
    }
    /// Replayed bindings of launches this device knows of: they started, whatever came next.
    /// Kept until a replay is caught up, through one cut short.
    private var replayedBound: [String: Launch] = [:]
    /// Uploads a launch was refused for (`bad_attachment`), also when the answer came late:
    /// a form sending them again uploads them anew instead.
    var refusedAttachments: Set<String> = []
    /// The launch New session sent last, while its answer is unknown: kept here, beyond the
    /// sheet, so a new try reuses its command id.
    var unansweredLaunch: UnansweredLaunch? {
        didSet {
            if unansweredLaunch != oldValue { UnansweredLaunch.store(unansweredLaunch, UnansweredLaunch.key(host: id)) }
            if unansweredLaunch?.commandID != oldValue?.commandID { launchAttempts = [:] }
        }
    }
    /// The unanswered launch's late result, until New session shows it (also kept across
    /// restarts of the app).
    var settledLaunch: SettledLaunch? {
        didSet { if settledLaunch != oldValue { SettledLaunch.store(settledLaunch, SettledLaunch.key(host: id)) } }
    }
    private(set) var hostName: String
    /// Called when `host` changed in a way worth storing (a new discovery key or grant).
    /// False if it couldn't be stored.
    var hostChanged: (() -> Bool)?
    /// Sending what the share extension left (`sendShared`).
    var sharing = false
    /// One that won't go: the user is told (host session, text).
    var sharedNotSent: ((String, String) -> Void)?
    /// A session's "needs you" changed (for the widget).
    var needsYouChanged: (() -> Void)?
    /// The channel caught up: what waits for a channel can go.
    var caughtUpHook: (() -> Void)?
    /// Whether the app still wants this Mac (`AppModel.wanted`): a try that failed is made
    /// again only then.
    var stillWanted: (() -> Bool)?
    /// The Mac removed this device, and said so (its `unpaired` on the channel, or a reply
    /// through the relay sealed with its key): the host goes from the list. Not called for a
    /// cleartext refusal, which anyone on the network could send.
    var removedByHost: (() -> Void)?
    /// The last try was refused in cleartext ("this device is not paired", say): shown, never
    /// acted on, with a way to forget the Mac here.
    private(set) var refused = false
    /// The last try failed because this app or denrei for Mac is too old for the other
    /// (docs/spec/05-protocol.md#versions-and-compatibility): the host's row and its sessions
    /// say which to update, until a channel is served again.
    private(set) var outdated: ConnectionError.Outdated?
    /// `outdated` came from the Mac on the channel, not from a cleartext abort.
    private var outdatedByMac = false
    /// Waits for the Mac's `unpaired.ack` to this device's `unpaired` on the channel.
    private var unpairWaiter: (attempt: Int, waiter: CheckedContinuation<Bool, Never>)?
    private var unpairAttempts = 0
    private var unpairTimer: Task<Void, Never>?
    /// The internet path, when the build has a gateway.
    var internet: InternetPath?
    /// The hub the internet path goes through, as the other paired Macs stand now
    /// (`HubLink.hub(for:among:device:)`): none for a Mac that isn't local-only.
    var hub: (() -> PairedHost?)?
    /// For the log: why no hub fits this Mac, with what the device knows of each Mac.
    var noHubBecause: (() -> String)?
    /// Every interface of the network is cellular, so no Mac can be found on it: the internet
    /// path starts at once instead of after `ChannelSession.internetAfter`.
    var noLocalNetwork = false
    /// The device outbox: its commands for this host go out after `caught_up`, and leave it
    /// once their result is seen.
    var outbox: Outbox?
    /// A command from the outbox has its result: refused, or done with a message (a stop
    /// with nothing to stop).
    var outboxSettled: ((OutboxEntry, CommandResult) -> Void)?
    typealias Connect = (PairedHost, DeviceKeys, Hello, @escaping @Sendable (InternetProgress) -> Void) async throws(
        ConnectionError
    ) -> ChannelSession.Connected
    /// Opens a channel to the host, as a test sets it. Otherwise on whichever path finishes
    /// first: the local network, or the internet path through `internet`.
    var connect: Connect?

    private let keys: DeviceKeys
    private var session: ChannelSession?
    /// The channel whose transport was lost, kept to be resumed on the next try
    /// (docs/spec/06-security.md#channel-resumption): after a brief drop, a change of network
    /// or path, or a return from the background while it is still in memory.
    private var kept: ChannelSession?
    /// Messages the reader took off a channel while it drained before the background (they
    /// are acknowledged), applied first when that channel is resumed.
    private var held: (session: ChannelSession, messages: [Data])?
    /// The last `stop`'s drain: a start waits for it, to resume the channel it keeps.
    private var closing: Task<Void, Never>?
    /// Counts the stops that don't keep the channel: one after a drain began overrules it.
    private var discards = 0
    /// While online over the internet: looks for the Mac on the local network, to move the
    /// channel there.
    private var lookingLocal: Task<Void, Never>?
    private var loop: Task<Void, Never>?
    /// Commands waiting for their result, by id; `attempt` tells a retry of the same command
    /// from an earlier try.
    private var pending: [String: (attempt: UInt64, waiter: CheckedContinuation<CommandResult, any Error>)] = [:]
    private var attempts: UInt64 = 0
    /// The sends of commands waiting for their result, by id: one still waiting for room on
    /// the channel is cancelled when its command is given up, so it never goes out.
    private var sends: [String: (attempt: UInt64, task: Task<Void, Never>)] = [:]
    private var hostCursor: Int64?
    /// Between `welcome` and `caught_up`: events are history and don't change state.
    private var replaying = false
    /// Online, and past the replay: what the sessions show is current.
    var caughtUp: Bool { state == .online && !replaying }
    private var wanted = false
    /// Moves on with every start and stop, so a loop that was stopped can't touch the state
    /// of the one that replaced it.
    private var generation = 0
    /// The last send, so commands reach the channel in the order they were made.
    private var lastSend: Task<Void, Never>?

    /// How long a command waits for its result.
    private static let resultTimeout: Duration = .seconds(30)
    /// Over the internet path, the local network is searched for the Mac this often.
    private static let lookLocalAgain: Duration = .seconds(30)
    /// How long a closing channel may take to send the outbox and read its results.
    private static let drainTime: Duration = .seconds(5)
    private var flushing = false
    /// The outbox changed during a flush: another one follows.
    private var flushAgain = false
    /// The generation whose channel is draining before it closes or is kept: its reader
    /// stays (taking only results) until that is done, as stopping it closes the channel.
    private var draining: Int?
    /// Host details from the channel couldn't be stored, and were rolled back.
    private var unstored = false
    /// A launch this device started from a session's screen (`/clear`): the Mac's screen
    /// opens it, in place of that session.
    var openLaunch: String?
    /// A copy that couldn't be made, asked for again: New Session opens with what was asked
    /// (`settledLaunch`).
    var changeRequest = false
    #if DEBUG
    /// Answers commands in place of a Mac (Demo.swift).
    var demoAnswer: ((Command.Op) -> CommandResult?)?
    /// Takes what goes out in place of a channel, as JSON: a result comes as any message (tests).
    var demoChannel: ((Data) -> Void)?
    #endif

    init(host: PairedHost, keys: DeviceKeys) {
        id = host.id.text
        self.host = host
        storedHost = host
        self.keys = keys
        hostName = host.name
        unansweredLaunch = UnansweredLaunch.stored(UnansweredLaunch.key(host: id))
        startedHere = UserDefaults.standard.stringArray(forKey: "launchesStartedHere." + id) ?? []
        sentLaunches = UserDefaults.standard.stringArray(forKey: "launchCommandsSent." + id) ?? []
        seenFailures = UserDefaults.standard.stringArray(forKey: "launchFailuresSeen." + id) ?? []
        dismissedNotices = (UserDefaults.standard.array(forKey: "hostNoticesDismissed." + id) as? [Int64]) ?? []
        for failure in [UnseenFailure].stored(UnseenFailure.key(host: id)) ?? [] {
            unseenFailureRecords[failure.id] = failure
            launches[failure.id] = failure.launch
            if failure.inferred == true { inferred.insert(failure.id) }
        }
        settledLaunch = SettledLaunch.stored(SettledLaunch.key(host: id))
    }

    /// Sessions in display order: most recent first within each section, then by id, so
    /// that sessions with the same time (none seen yet, say) keep their places.
    func sessions(in section: SessionSection) -> [SessionModel] {
        sessions.values
            .filter { $0.summary.section == section }
            .sorted { ($0.lastActivity, $1.id) > ($1.lastActivity, $0.id) }
    }

    private func newSession(_ summary: SessionSummary) -> SessionModel {
        let model = SessionModel(summary: summary)
        model.side.offered = sideChat
        model.cancelsPrompts = promptCancel
        model.host = host.id
        // Of one the user named, it may be that name (`SessionModel.summary`).
        let title = conversationTitles.removeValue(forKey: summary.id)
        if summary.label?.isEmpty ?? true { model.conversationTitle = title }
        return model
    }

    var needsAttention: Int {
        sessions.values.count { $0.summary.section == .needsYou }
    }

    // MARK: Lifecycle

    /// Connects, and reconnects with backoff until `stop()`.
    func start() {
        wanted = true
        guard loop == nil else { return }
        generation += 1
        let generation = generation
        // The stop before this one, taken now: a stop before the reader runs sets its own
        // `closing`, which waits for this reader.
        let previous = closing
        loop = Task { await run(generation, after: previous) }
    }

    /// The user asked to connect: one waiting to try again (or that stopped trying) tries
    /// now.
    func connectNow() {
        if loop != nil, state != .online, state != .connecting { stop(keep: true) }
        start()
    }

    /// Closes the connection (the app went to the background, or the host was removed). The
    /// task ends once the host was told and the channel closed. `sendOutbox`: what waits in
    /// the outbox goes first, and its results are read, within the time left. `keep`: the
    /// channel lets its transport go instead, and is kept to be resumed on the next start,
    /// unless one has begun meanwhile.
    @discardableResult
    func stop(sendOutbox: Bool = false, keep: Bool = false) -> Task<Void, Never>? {
        wanted = false
        if !keep { discards += 1 }
        let discards = discards
        lastSend = nil
        let reader = loop
        loop = nil
        var closing: Task<Void, Never>?
        if let session {
            let drained = generation
            draining = drained
            let outbox = sendOutbox ? outbox : nil
            let host = id
            closing = Task {
                await withDeadline(Self.drainTime, fallback: ()) {
                    guard let outbox else {
                        try? await session.flush()
                        return
                    }
                    // Commands still waiting in the outbox (a share behind another send, say)
                    // go too, each as the outbox has it when its turn comes, and any added
                    // meanwhile; their results are read until the channel closes.
                    var sent: Set<String> = []
                    while !Task.isCancelled {
                        let due = outbox.entries(host: host).filter {
                            !$0.stale(nowMS: Date.now.unixMilliseconds) && $0.json.count <= Channel.maxPlaintext
                        }
                        if due.isEmpty { break }
                        for entry in due where !sent.contains(entry.commandID) {
                            guard (try? await session.send(json: entry.json)) != nil else { return }
                            sent.insert(entry.commandID)
                            if entry.pushed == nil { try? outbox.pushed(entry.commandID, nowMS: Date.now.unixMilliseconds) }
                        }
                        try? await session.flush()
                        try? await Task.sleep(for: .milliseconds(100))
                    }
                }
                // Kept: the reader sees the transport go, and ends once it has taken what came
                // before (held for the resumption). A start meanwhile waits for this, and
                // resumes it; a stop that doesn't keep, since, closes it.
                // Only once the reader has ended: one still holding a message it took would drop
                // it, and the resumption wouldn't bring it again.
                var kept = false
                if keep {
                    await session.detach(.closed)
                    let ended = await withDeadline(Self.drainTime, fallback: false) {
                        await reader?.value
                        return true
                    }
                    if ended { kept = await session.kept }
                }
                if kept, self.discards == discards, self.session == nil, self.kept == nil {
                    self.kept = session
                } else {
                    reader?.cancel()
                    await session.close()
                    if self.held?.session === session { self.held = nil }
                }
                if self.draining == drained { self.draining = nil }
            }
            self.closing = closing
        } else {
            reader?.cancel()
            // A try under way, which may be resuming the kept channel, ends first: one that
            // resumed it meanwhile lets its transport go again, so the next start finds it
            // kept. (Its resumption has a deadline, and stops when cancelled.)
            if keep, kept != nil, let reader {
                closing = Task { await reader.value }
                self.closing = closing
            }
        }
        lookingLocal?.cancel()
        lookingLocal = nil
        if !keep, let kept {
            self.kept = nil
            held = nil
            Task { await kept.close() }
        }
        generation += 1
        session = nil
        failPending(ConnectionError.closed)
        state = .offline
        path = nil
        progress = nil
        return closing
    }

    private func current(_ generation: Int) -> Bool {
        generation == self.generation && !Task.isCancelled
    }

    /// The app no longer wants this Mac (`stillWanted`): the loop ends, and a network change
    /// doesn't start it again; the next `start()` does.
    private func unwanted() -> Bool {
        guard stillWanted?() == false else { return false }
        Log.shared.add("host \(id.prefix(6)): no longer wanted; not tried again")
        wanted = false
        return true
    }

    /// The network changed (`NWPathMonitor`): a connection that is waiting to try again
    /// tries at once, and one under way or online starts over when the interfaces changed
    /// (its sockets may be on one that is gone) (docs/spec/04-transport.md#choosing-a-path).
    func networkChanged(interfaces: Bool) {
        guard wanted else { return }
        switch state {
        case .failed, .offline:
            // Waiting to try a Mac the app no longer wants: it isn't tried now.
            if unwanted() { return }
        case .connecting, .online: guard interfaces else { return }
        }
        Log.shared.add("host \(id.prefix(6)): the network changed; connecting again")
        if let session, state == .online {
            // The reader sees the transport go, and the next try moves the channel to
            // whichever path answers first.
            Task { await session.detach(.network(ConnectionError.Reason.networkChanged)) }
            return
        }
        stop(keep: true)
        start()
    }

    /// Whether the host can be looked for at all: on the local network, or over the internet
    /// path with its grant for this device.
    private var reachable: Bool {
        host.discoveryKey != nil || host.lastAddress != nil
            || (internet != nil && host.usableGrant(device: keys.signer.publicKey) != nil)
    }

    /// The retry backoff (docs/spec/04-transport.md#connection-lifecycle-device): 0.5 s to
    /// 30 s, or 5 s to 60 s after an internet attempt, which costs the Mac a gathering.
    struct Backoff {
        static let local: ClosedRange<Duration> = .milliseconds(500) ... .seconds(30)
        static let internet: ClosedRange<Duration> = .seconds(5) ... .seconds(60)
        private var local = Backoff.local.lowerBound
        private var internet = Backoff.internet.lowerBound

        /// The wait before the next try, with jitter (75 % to 125 %), after a try that sent an
        /// internet offer or not.
        mutating func next(offered: Bool) -> Duration {
            let delay = offered ? internet : local
            if offered {
                internet = min(internet * 2, Backoff.internet.upperBound)
            } else {
                local = min(local * 2, Backoff.local.upperBound)
            }
            return delay * Double.random(in: 0.75...1.25)
        }

        mutating func reset() { self = Backoff() }
    }

    private func run(_ generation: Int, after previous: Task<Void, Never>?) async {
        // The channel the last stop drains is kept, or closed, first.
        await previous?.value
        guard reachable else {
            // Nothing to look for on the network.
            guard generation == self.generation else { return }
            state = .failed(String(localized: "Pair this Mac again to find it on the local network."))
            loop = nil
            return
        }
        var backoff = Backoff()
        var retryAfter: UInt64?
        while wanted, current(generation) {
            state = .connecting
            progress = nil
            var wasOnline = false
            let offered = Offered()
            do {
                try await connectOnce(generation, online: &wasOnline, offered: offered)
            } catch let error as ConnectionError {
                guard current(generation) else { break }
                if case .unpaired(let enrollment) = error, removedHere(as: enrollment) {
                    Log.shared.add("host \(id.prefix(6)): the Mac removed this device")
                    session = nil
                    path = nil
                    failPending(error)
                    state = .failed(error.userText)
                    wanted = false
                    removedByHost?()
                    break
                }
                // Not for an abort that says which side to update: forgetting the Mac
                // wouldn't help.
                refused = error.refusal != nil && error.outdated == nil
                if case .outdated = error {
                    // The Mac's own word: kept through later failures, until a welcome.
                    outdatedByMac = true
                    outdated = error.outdated
                } else if !outdatedByMac {
                    // A cleartext abort that says so is shown until the next try, and never
                    // replaces the Mac's own word.
                    outdated = error.outdated
                }
                retryAfter = error.retryAfter
                session = nil
                path = nil
                if kept != nil, wasOnline {
                    // The transport went, and the channel is kept: the next try resumes it,
                    // and commands waiting for their results may still get them.
                    state = .connecting
                } else {
                    if kept == nil { failPending(error) }
                    state = .failed(explain(error))
                }
                Log.shared.add("host \(id.prefix(6)): \(error.description)")
            } catch {
                guard current(generation) else { break }
                failPending(error)
                session = nil
                path = nil
                state = .failed(error.userText)
            }
            progress = nil
            guard wanted, current(generation) else { break }
            // No longer wanted (the user left its screens): no more offers. A kept channel
            // stays, to be resumed by the next start, and so do commands waiting for results.
            if unwanted() { break }
            // A connection that worked starts the backoff over.
            if wasOnline { backoff.reset() }
            var delay = backoff.next(offered: offered.value)
            // The gateway asked to wait before the next offer.
            if let after = retryAfter { delay = max(delay, .seconds(Int64(clamping: after))) }
            // The Mac said one side is too old: nothing changes until one is updated, and
            // the app tries again sooner when it comes to the foreground.
            if outdatedByMac { delay = max(delay, Self.outdatedRetry) }
            retryAfter = nil
            try? await Task.sleep(for: delay)
            // Left while it waited.
            if current(generation), unwanted() { break }
        }
        guard generation == self.generation else { return }
        if state == .connecting || state == .online { state = .offline }
        path = nil
        progress = nil
        loop = nil
    }

    /// Whether a try sent an internet offer, which sets the backoff.
    nonisolated private final class Offered: Sendable {
        private let flag = Mutex(false)
        var value: Bool { flag.withLock { $0 } }
        func set() { flag.withLock { $0 = true } }
    }

    /// What the host list shows while an internet attempt is under way.
    private func progressed(_ progress: InternetProgress, _ generation: Int) {
        guard current(generation), state == .connecting else { return }
        self.progress = progress
    }

    /// How long to wait before trying a Mac again that said one side is too old.
    static let outdatedRetry: Duration = .seconds(300)

    /// What to update when one side is too old for the other: this app, or denrei for Mac on
    /// this host.
    func update(_ side: ConnectionError.Outdated) -> String {
        switch side {
        case .app: String(localized: "Update Denrei on this iPhone.")
        case .mac: String(localized: "Update Denrei for Mac on \(host.name).")
        }
    }

    /// Why connecting failed, for the host list. A refusal arrives before the host is
    /// authenticated, so it is shown, never acted on: the device keeps trying.
    private func explain(_ error: ConnectionError) -> String {
        if let side = error.outdated { return update(side) }
        return switch error {
        case .notFound:
            String(localized: "The Mac wasn't found on this network. Is it awake, with Denrei running, on the same Wi-Fi or Personal Hotspot?")
        // Through a hub, the internet path's answer is the hub's.
        case .noAnswer where triedHub != nil:
            String(localized: "\(triedHub ?? "") didn't answer over the internet in time.")
        case .relay(.offline) where triedHub != nil:
            String(localized: "\(triedHub ?? "") isn't reachable over the internet. Is it awake, with Denrei for Mac running?")
        case .noDirectPath where triedHub != nil:
            String(localized: "This network can't connect directly to \(triedHub ?? ""). Try the iPhone's Personal Hotspot, or the same Wi-Fi as \(hostName).")
        case .relay(.rateLimited) where triedHub != nil:
            String(localized: "Too many requests to \(triedHub ?? "") over the internet for now. Trying again later.")
        case .noAnswer:
            String(localized: "The Mac didn't answer over the internet in time.")
        case .relay(.offline):
            String(localized: "The Mac isn't reachable over the internet. Is it awake, with Denrei for Mac running?")
        case .noDirectPath:
            String(localized: "This network can't connect directly to the Mac. Try the iPhone's Personal Hotspot, or the same Wi-Fi as the Mac.")
        case .relay(.rateLimited):
            String(localized: "Too many requests to the Mac over the internet for now. Trying again later.")
        case _ where error.refusal != nil:
            // Cleartext: only a reason the Mac gives is shown.
            if let known = error.refusal.flatMap(ConnectionError.refusalReason) {
                String(localized: "The Mac refused this device (\(known)). If it was removed there, pair again.")
            } else {
                String(localized: "The connection was refused. If this device was removed at the Mac, pair again.")
            }
        default:
            error.userText
        }
    }

    private func connectOnce(_ generation: Int, online: inout Bool, offered: Offered) async throws {
        // Without a cursor (a cold start), the host-wide events retained: launches that ended
        // while this device was away, whose sessions may still be listed (rc off).
        let resume = Hello.Resume(host: hostCursor ?? 0, sessions: sessions.mapValues(\.lastSeq).filter { $0.value > 0 })
        let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0"
        let build = Int(Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "")
        let hello = Hello(app: .init(version: version, build: build), resume: resume, history: 300)
        let progress: @Sendable (InternetProgress) -> Void = { [weak self] progress in
            if progress == .offered { offered.set() }
            Task { @MainActor in self?.progressed(progress, generation) }
        }
        let kept = self.kept
        let hub = internet == nil ? nil : self.hub?()
        triedHub = hub?.name
        if host.localOnly, internet != nil {
            if let hub, let to = HubLink.forward(to: host, via: hub) {
                Log.shared.add("host \(id.prefix(6)): hub \(hub.id.text.prefix(6)) selected, forward \(to)")
            } else {
                Log.shared.add("host \(id.prefix(6)): no hub (\(noHubBecause?() ?? "unknown"))")
            }
        }
        // Asked again before each offer: the user may turn the link off, or forget the hub.
        let linked: HubLink.Check? = hub.map { hub in
            { @MainActor [weak self] in self?.hub?()?.id == hub.id }
        }
        let reconnection: ChannelSession.Reconnection
        if let connect {
            reconnection = .connected(try await connect(host, keys, hello, progress))
        } else {
            do {
                reconnection = try await ChannelSession.reconnect(
                    to: host, via: hub, linked: linked, keys: keys, hello: hello, internet: internet, kept: kept,
                    internetAfter: noLocalNetwork ? .zero : ChannelSession.internetAfter, progress: progress)
            } catch {
                // Refused by the host, or ended otherwise: the next try runs the handshake.
                if let kept {
                    let ended = await kept.closeReason != nil
                    if ended, self.kept === kept { self.kept = nil }
                }
                throw error
            }
        }
        let session: ChannelSession
        let welcome: Data?
        let (address, channelPath): (String?, ChannelPath)
        switch reconnection {
        case .resumed(let moved):
            (session, welcome, address, channelPath) = (moved.session, nil, moved.address, moved.path)
        case .connected(let connected):
            (session, welcome, address, channelPath) = (connected.session, connected.welcome, connected.address, connected.path)
            if let kept, current(generation) {
                // A new channel instead: the kept one has ended, and with it the results
                // still to come on it.
                if self.kept === kept { self.kept = nil }
                held = nil
                Task { await kept.close() }
                failPending(ConnectionError.disconnected)
            }
        }
        /// The channel lost its transport and is kept: not closed here.
        var keepSession = false
        defer { if !keepSession { Task { await session.close() } } }
        guard current(generation) else {
            if case .resumed(let moved) = reconnection {
                // Resumed after all, but stopped meanwhile: kept again, or closed by `stop`.
                keepSession = true
                await moved.detach()
            }
            throw ConnectionError.closed
        }
        self.session = session
        path = channelPath
        if case .internet = channelPath { throughHub = hub?.name }
        let logged = channelPath.logged + (throughHub == nil ? "" : ", through \(hub?.id.text.prefix(6) ?? "")")
        self.progress = nil
        unstored = false
        // Found here: the next search tries this address if no tag answers. Only a cache: if
        // it can't be stored, that is logged and nothing else changes. The internet path has
        // no such address.
        if host.update(reachedAt: address) { storeCache() }
        if let welcome {
            Log.shared.add("host \(id.prefix(6)): connected (\(logged))")
            handle(welcome)
            try endIfUnstored(&online)
        } else {
            Log.shared.add("host \(id.prefix(6)): resumed (\(logged))")
            self.kept = nil
            state = .online
            // What the drain took off this channel before the background, in order.
            if let held, held.session === session {
                self.held = nil
                for data in held.messages {
                    handle(data)
                    try endIfUnstored(&online)
                }
            }
            if !replaying { resumed() }
        }
        if state == .online { online = true }
        lookForLocal(session, generation)
        defer {
            // Only its own: after a stop (which cancels it), a later start may have begun
            // another search while this reader unwinds.
            if generation == self.generation {
                lookingLocal?.cancel()
                lookingLocal = nil
            }
        }
        while true {
            do {
                try await read(session, generation, online: &online)
                break
            } catch let lost as Lost {
                // A move to the local network under way ends first: the channel either runs
                // there, and the messages go on, or is kept for the next try.
                if let looking = lookingLocal {
                    lookingLocal = nil
                    looking.cancel()
                    await looking.value
                }
                guard current(generation) else {
                    // Stopped meanwhile: `stop` keeps the channel, or closes it.
                    keepSession = true
                    throw lost.error
                }
                if await session.kept {
                    keepSession = true
                    if current(generation) {
                        self.kept = session
                        self.session = nil
                    }
                } else if await session.closeReason == nil, current(generation) {
                    // Moved to the local network meanwhile: the messages go on.
                    continue
                }
                throw lost.error
            }
        }
        throw await session.closeReason ?? ConnectionError.closed
    }

    /// The channel's transport was lost (or it ended) while reading.
    private struct Lost: Error {
        let error: ConnectionError
    }

    /// While the channel runs over the internet path, looks for the Mac on the local
    /// network now and then, and moves the channel there once it shows up
    /// (docs/spec/04-transport.md#connection-lifecycle-device).
    private func lookForLocal(_ session: ChannelSession, _ generation: Int) {
        lookingLocal?.cancel()
        lookingLocal = nil
        guard case .internet? = path else { return }
        lookingLocal = Task { [weak self] in
            while !Task.isCancelled {
                // The host as it is now: its discovery key may have been rotated meanwhile.
                guard let host = self?.host else { return }
                if host.discoveryKey != nil {
                    do {
                        let moved = try await ChannelSession.moveToLocal(session, host: host)
                        self?.movedToLocal(moved, generation)
                        return
                    } catch {}
                }
                do { try await Task.sleep(for: Self.lookLocalAgain) } catch { return }
            }
        }
    }

    private func movedToLocal(_ moved: ChannelSession.Moved, _ generation: Int) {
        // Even once the look was called off: the channel runs there now.
        guard generation == self.generation, session === moved.session else { return }
        path = moved.path
        if host.update(reachedAt: moved.address) { storeCache() }
        Log.shared.add("host \(id.prefix(6)): moved to the local network")
    }

    /// What `caught_up` starts that a resumed channel goes on with: uploads and the outbox
    /// go out again.
    private func resumed() {
        for model in sessions.values { model.images.resume(to: self) }
        launchDraft?.images.resume(to: self)
        flushOutbox()
        // Shares, as after `caught_up`.
        caughtUpHook?()
    }

    /// Reads the channel's messages until it ends or its transport goes.
    private func read(_ session: ChannelSession, _ generation: Int, online: inout Bool) async throws {
        var messages = session.messages.makeAsyncIterator()
        while true {
            let next: Data?
            do throws(ConnectionError) { next = try await messages.next() } catch { throw Lost(error: error) }
            guard let data = next else { return }
            if draining == generation, !Task.isCancelled {
                // Only results of outbox commands. The rest waits for the channel's resumption:
                // it won't come again.
                if case .result(let r)? = try? ServerMessage(json: data) {
                    if let command = lateLaunchCommand(r) {
                        lateLaunchResult(r, command: command)
                    } else if let id = r.id ?? (r.commandID.isEmpty ? nil : r.commandID) {
                        settled(id, r)
                    }
                    continue
                }
                if held?.session !== session { held = (session, []) }
                held?.messages.append(data)
                continue
            }
            guard current(generation) else { throw ConnectionError.closed }
            handle(data)
            try endIfUnstored(&online)
            if state == .online { online = true }
        }
    }

    /// Ends the channel once host details from it couldn't be stored (they were rolled
    /// back): the next channel's welcome brings them again, a rotated discovery key included.
    /// It doesn't count as having been online, so the backoff grows while storing keeps
    /// failing.
    private func endIfUnstored(_ online: inout Bool) throws(ConnectionError) {
        guard unstored else { return }
        unstored = false
        online = false
        throw .unexpected(ConnectionError.Reason.unstored)
    }

    private func handle(_ data: Data) {
        let message: ServerMessage
        do {
            message = try ServerMessage(json: data)
        } catch {
            Log.shared.add("host \(id.prefix(6)): undecodable message")
            return
        }
        switch message {
        case .welcome(let w):
            welcomes += 1
            state = .online
            refused = false
            outdated = nil
            outdatedByMac = false
            replaying = true
            hostName = w.host.name
            sideChat = w.host.sideChat
            promptCancel = w.host.promptCancel
            for model in sessions.values {
                model.side.offered = sideChat
                model.cancelsPrompts = promptCancel
            }
            var changed = host.update(discoveryKey: w.host.discoveryKey)
            // Every welcome brings a grant for the relay that lasts longer than the last.
            if host.update(grant: w.host.grant, device: keys.signer.publicKey) { changed = true }
            // The enrollment sealed messages carry: the daemon's current one. One that replaces
            // another was made by a pairing this device didn't keep.
            let enrolled = host.enrollment
            if host.update(enrollment: w.host.enrollment) {
                changed = true
                if enrolled != nil {
                    Log.shared.add("host \(id.prefix(6)): paired again at the Mac")
                }
            }
            if host.name != w.host.name {
                host.name = w.host.name
                changed = true
            }
            // A Mac that uses the local network only: its grant isn't used from now on.
            if host.update(localOnly: !w.host.internet) { changed = true }
            // A hub relays channels to the local-only Macs on its network.
            if host.update(hub: w.host.hub) { changed = true }
            if changed { storeDetails() }
            // The Mac's own addresses, which link it to a hub: a cache, as the last address.
            if host.update(addresses: w.host.addrs) {
                Log.shared.add("host \(id.prefix(6)): addresses \(host.addresses.joined(separator: " "))")
                storeCache()
            }
            // A session may have been named, and its name cleared, meanwhile.
            conversationTitles = [:]
            let listed = Set(w.sessions.map(\.id))
            for s in w.sessions {
                let model = sessions[s.id] ?? newSession(s)
                sessions[s.id] = model
                model.welcomed(s)
            }
            // The Mac lists open sessions only: one missing has closed meanwhile.
            for (id, model) in sessions where !listed.contains(id) {
                let open = model.summary.status != .closed
                model.markClosed()
                if open { closed(model) }
            }
            for (sid, reason) in w.gaps {
                sessions[sid]?.noteGap(reason)
            }
            // The welcome lists the active ones; one missing has ended meanwhile, and the
            // replay may say how (`caughtUp` settles it otherwise).
            // A bound launch whose session is open but rc off isn't listed, yet still runs.
            welcomedLaunches = Set(w.launches.map(\.id))
                .union(w.sessions.filter { $0.status != .closed }.compactMap(\.launchID))
            startedSinceWelcome = []
            for launch in w.launches {
                claim(launch)
                overrule(launch.id)
                launches[launch.id] = launch
            }
            // Bound while this device was away, then disconnected (so not listed as a launch):
            // its open session names it.
            for s in w.sessions where s.status != .closed {
                guard let lid = s.launchID, launches[lid]?.state == .starting || inferred.contains(lid) else {
                    continue
                }
                overrule(lid)
                launches[lid]?.reason = nil
                launches[lid]?.state = .bound
                launches[lid]?.session = s.id
                launches[lid]?.attachHint = s.attachHint
            }
        case .event(let e):
            if e.s.isEmpty {
                hostCursor = max(hostCursor ?? 0, e.seq)
                switch e.body {
                case .launchUpdated(let launch):
                    applyLaunch(launch)
                case let .notice(level, code, text, launch, _):
                    launchNotice(code, launch)
                    // About a launch not bound to a session (one that couldn't be stopped);
                    // replayed too, when recent. One that says a stop succeeded only takes
                    // the failure's notice away.
                    let recent = Date.now.unixMilliseconds - e.at < 24 * 3600 * 1000
                    if code != "launch.stopped", recent, !dismissedNotices.contains(e.seq),
                       !hostNotices.contains(where: { $0.id == e.seq }) {
                        hostNotices.append(HostNotice(
                            id: e.seq, level: level, text: text.userText, launch: launch))
                    }
                default:
                    break
                }
                return
            }
            // Before: a session new here that needs you changes the widget too.
            let needed = sessions[e.s].map { $0.summary.section == .needsYou }
            if case .sessionUpdated(let s) = e.body, sessions[e.s] == nil {
                let model = newSession(s)
                // Replayed, so not in the welcome's list: it has closed.
                if replaying { model.markClosed() }
                sessions[e.s] = model
                giveDrafts()
            }
            if case let .notice(_, code, _, launch, _) = e.body { launchNotice(code, launch) }
            let open = sessions[e.s].map { $0.summary.status != .closed } ?? false
            if case let .promptState(command, state, _, _) = e.body, state == .discarded || state == .rejected, let sent = sentPrompts.first(where: { $0.commandID == command }) {
                // What a launch was sent with, not delivered: its row says so, with the words, or they
                // go back into the composer.
                sessions[e.s]?.handed(sent.commandID, sent.request.prompt, attachments: sent.request.attachments)
            }
            sessions[e.s]?.apply(e, live: !replaying)
            if !replaying, let model = sessions[e.s], (model.summary.section == .needsYou) != needed {
                needsYouChanged?()
            }
            if open, let model = sessions[e.s], model.summary.status == .closed { closed(model) }
        case .caughtUp:
            replaying = false
            for model in sessions.values { model.caughtUp() }
            // Uploads cut off by the connection go on, also of drafts not shown now.
            for model in sessions.values { model.images.resume(to: self) }
            launchDraft?.images.resume(to: self)
            caughtUpHook?()
            // One whose binding was replayed, and that isn't listed, started and has ended since
            // (unless the replay said how it ended).
            for (id, bound) in replayedBound.sorted(by: { $0.key < $1.key })
            where !welcomedLaunches.contains(id) && !startedSinceWelcome.contains(id) && launches[id]?.active != false {
                overrule(id)
                inferred.insert(id)
                launches[id] = bound
                launches[id]?.state = .ended
                endedSeen(id)
            }
            // Listed through its open session only (rc off): bound, as replayed.
            for (id, bound) in replayedBound where welcomedLaunches.contains(id) && launches[id] == nil {
                launches[id] = bound
            }
            replayedBound = [:]
            // Active when last seen, but not any more, and the replay didn't say how it ended.
            for (id, launch) in launches.sorted(by: { $0.key < $1.key })
            where launch.active && !welcomedLaunches.contains(id) && !startedSinceWelcome.contains(id) {
                inferred.insert(id)
                endedSeen(id)
                launches[id]?.state = launch.state == .starting ? .failed : .ended
                if launch.state == .starting {
                    launches[id]?.reason = MacText(String(localized: "It ended while this device wasn't connected."))
                    if unseenHere(id), let failed = launches[id] {
                        unseenFailureRecords[id] = UnseenFailure(failed, inferred: true)
                    }
                }
            }
            // As the launches stand now.
            settleCopies()
            trimLaunches()
            flushOutbox()
        case .sidePartial(let partial):
            sessions[partial.s]?.side.apply(partial)
        case .host(let update):
            // A device was revoked at the Mac: its tags change.
            if host.update(discoveryKey: update.discoveryKey) { storeDetails() }
        case .result(let r):
            if let id = r.id, let waiter = pending.removeValue(forKey: id)?.waiter {
                waiter.resume(returning: r)
            } else if let command = lateLaunchCommand(r) {
                lateLaunchResult(r, command: command)
            } else if let id = r.id ?? (r.commandID.isEmpty ? nil : r.commandID) {
                // The result of an outbox command whose wait ended: it names the command by
                // `command_id`.
                settled(id, r)
            }
        case .unpairedAck(let enrollment):
            // The Mac took this device's `unpaired`, for the enrollment held (or the one it
            // has, if this device never learned it).
            guard let enrollment, host.enrollment == nil || enrollment == host.enrollment else { return }
            unpaired(true)
        case .refused, .unknown:
            // A refusal comes only in place of `welcome`.
            break
        }
    }

    // MARK: Unpairing

    /// Whether an `unpaired` for `enrollment` removes this device's pairing with the host: the
    /// enrollment it holds, or any when it holds none (from a channel just authenticated, or
    /// an `rtc.reject`, which names none).
    private func removedHere(as enrollment: Int64?) -> Bool {
        guard let enrollment, let held = host.enrollment else { return true }
        return enrollment == held
    }

    /// Tells the Mac on the open channel that this device unpaired itself, and waits up to
    /// `unpairWait` (sending included) for its `unpaired.ack`. False when there is no
    /// channel, or no answer in time. `still` is asked right before it is sealed: false (the
    /// user stopped trying meanwhile) sends nothing.
    func sendUnpaired(still: @escaping @Sendable () async -> Bool = { true }) async -> Bool {
        guard let session, state == .online, unpairWaiter == nil else { return false }
        unpairAttempts += 1
        let attempt = unpairAttempts
        return await withCheckedContinuation { (c: CheckedContinuation<Bool, Never>) in
            unpairWaiter = (attempt, c)
            let sending = Task { _ = try? await session.send(json: Data(#"{"t":"unpaired"}"#.utf8), if: still) }
            unpairTimer = Task { [weak self] in
                try? await Task.sleep(for: Self.unpairWait)
                // Not sent by now: it doesn't go out after all.
                sending.cancel()
                self?.unpaired(false, attempt: attempt)
            }
        }
    }

    /// Ends the wait for `unpaired.ack` (of `attempt`, or whichever is under way).
    private func unpaired(_ acked: Bool, attempt: Int? = nil) {
        guard let (current, waiter) = unpairWaiter, attempt == nil || attempt == current else { return }
        unpairWaiter = nil
        unpairTimer?.cancel()
        unpairTimer = nil
        waiter.resume(returning: acked)
    }

    /// How long the Mac has to answer `unpaired` on the channel.
    static let unpairWait: Duration = .seconds(5)

    // MARK: Host details

    /// Stores the host after a change from the channel. If it can't be, the change is
    /// rolled back and the channel ends (`endIfUnstored`), so the next welcome brings it again.
    /// Turns reaching this Mac through a hub on or off (the row's **Reach Through**). The
    /// channel up now stays; the next try follows the switch. False if it can't be stored.
    @discardableResult
    func setHubLink(on: Bool) -> Bool {
        guard host.hubLinkOff == on else { return true }
        host.hubLinkOff = !on
        return store()
    }

    private func storeDetails() {
        if !store() { unstored = true }
    }

    /// Stores the host. If it can't be, the host goes back to how it was last stored, so the
    /// same change offered again is new again (and isn't acknowledged as one already kept).
    /// False then.
    private func store() -> Bool {
        if hostChanged?() ?? true {
            storedHost = host
            return true
        }
        Log.shared.add("host \(id.prefix(6)): cannot store its new details")
        host = storedHost
        return false
    }

    /// Stores the host after a change to what is only a cache (the last address). A failure
    /// is logged; the change stays in memory, and nothing waits on it.
    private func storeCache() {
        if hostChanged?() ?? true {
            storedHost = host
        } else {
            Log.shared.add("host \(id.prefix(6)): cannot store its last address")
        }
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
        let due = outbox.entries(host: id).filter { !$0.stale(nowMS: Date.now.unixMilliseconds) }.map(\.commandID)
        guard !due.isEmpty else { return }
        flushing = true
        flushAgain = false
        Task { [weak self] in
            for commandID in due {
                guard let self else { return }
                // As the outbox has it when its turn comes: discarded, settled, gone stale or
                // sent again meanwhile.
                let current: @MainActor () -> Data? = { [id] in
                    outbox.entries(host: id)
                        .first { $0.commandID == commandID && !$0.stale(nowMS: Date.now.unixMilliseconds) }?.json
                }
                // Written: from now on it may have run (sent, not confirmed).
                let written: @MainActor () -> Void = {
                    if outbox.entries.first(where: { $0.commandID == commandID })?.pushed == nil {
                        try? outbox.pushed(commandID, nowMS: Date.now.unixMilliseconds)
                    }
                }
                do {
                    settled(commandID, try await send(json: current, id: commandID, written: written))
                } catch is Skipped {
                    continue
                } catch ConnectionError.channel(.tooLarge) {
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

    /// A launch the Mac took from this device, until its first `launch.updated` arrives
    /// (which may already have). For one `resent`, unknown here and not in the welcome, the
    /// answer is likely a stored one, for a launch that isn't active now: it shows as ended
    /// until an event says otherwise.
    func acceptedLaunch(_ launch: Launch, resent: Bool = false) {
        startedSinceWelcome.insert(launch.id)
        if !startedHere.contains(launch.id) { startedHere = Array((startedHere + [launch.id]).suffix(100)) }
        if let known = launches[launch.id] {
            // Its failure came first (a replay before a retry's stored answer).
            if known.state == .failed, unseenHere(launch.id) {
                unseenFailureRecords[launch.id] = UnseenFailure(known, inferred: inferred.contains(launch.id))
            }
            return
        }
        var launch = launch
        if let s = sessions.values.first(where: { $0.summary.launchID == launch.id && $0.summary.status != .closed }) {
            // Bound already, and its session listed (rc off, so not in welcome.launches).
            launch.state = .bound
            launch.session = s.id
            launch.attachHint = s.summary.attachHint
        } else if resent, !replaying, !welcomedLaunches.contains(launch.id) {
            inferred.insert(launch.id)
            endedSeen(launch.id)
            launch.state = .ended
            launch.reason = MacText(String(localized: "It isn't running on the Mac any more."))
        }
        launches[launch.id] = launch
    }

    /// The result of the unanswered launch, come after its wait was given up.
    func dismissNotice(_ id: Int64) {
        hostNotices.removeAll { $0.id == id }
        if !dismissedNotices.contains(id) { dismissedNotices = Array((dismissedNotices + [id]).suffix(100)) }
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

    /// What was kept about launches, when the host is forgotten.
    func forgetLaunches() {
        dismissedNotices = []
        startedHere = []
        sentLaunches = []
        seenFailures = []
        unseenFailureRecords = [:]
    }

    /// The reason of a failed launch was shown, or dismissed.
    func sawFailure(_ id: String) {
        unseenFailureRecords[id] = nil
        // Seen: a replay of its failure (a cold start) doesn't bring it back. One only
        // inferred isn't the Mac's reason: that may still come, and is shown.
        if !inferred.contains(id), !seenFailures.contains(id) { seenFailures = Array((seenFailures + [id]).suffix(100)) }
    }

    /// The command id of the unanswered launch, if `r` is its result: named by command id,
    /// or only by the request id of one of its attempts.
    private func lateLaunchCommand(_ r: CommandResult) -> String? {
        guard let unanswered = unansweredLaunch?.commandID else { return nil }
        if !r.commandID.isEmpty { return r.commandID == unanswered ? unanswered : nil }
        return r.id.flatMap { launchAttempts[$0] } == unanswered ? unanswered : nil
    }

    private func lateLaunchResult(_ r: CommandResult, command: String) {
        guard let unanswered = unansweredLaunch, command == unanswered.commandID else { return }
        unansweredLaunch = nil
        launchAttempts = [:]
        if r.code == "bad_attachment" { refusedAttachments.formUnion(unanswered.request.attachments) }
        guard r.ok, let id = Self.launchID(r) else {
            settledLaunch = SettledLaunch(
                commandID: command,
                refusal: LaunchRefusal.text(
                    r.ok ? CommandFailed(code: "bad_response", message: nil) : CommandFailed(code: r.code, message: r.message),
                    for: .start),
                request: unanswered.request, attachmentsRefused: r.code == "bad_attachment" ? true : nil)
            return
        }
        let q = unanswered.request
        acceptedLaunch(
            Launch(id: id, agent: q.agent, path: q.candidate.path, worktree: q.worktree, state: .starting), resent: true)
        settledLaunch = SettledLaunch(commandID: command, launch: id)
        giveDraft(q.draft, of: id)
    }

    /// What the Mac says of a launch now overrules what was inferred of it: a failure
    /// inferred is no longer one to tell.
    private func overrule(_ id: String) {
        guard inferred.remove(id) != nil else { return }
        if unseenFailureRecords[id] != nil { unseenFailureRecords[id] = nil }
    }

    /// Keeps the latest `keptEnded` launches that have ended, beside those still in use: an
    /// unseen failure, a late answer to show, an open session's.
    /// The order launches were seen ended in, as events came: the oldest are let go first.
    private func endedSeen(_ id: String) {
        endedCount += 1
        endedOrder[id] = endedCount
    }

    private func trimLaunches() {
        let ended = launches.values.filter { !$0.active }.map(\.id)
        endedOrder = endedOrder.filter { launches[$0.key].map { !$0.active } ?? false }
        guard ended.count > Self.keptEnded else { return }
        let open = Set(sessions.values.filter { $0.summary.status != .closed }.compactMap(\.summary.launchID))
        let inUse = { (id: String) in
            self.unseenFailureRecords[id] != nil || self.settledLaunch?.launch == id || open.contains(id)
                || self.stopFailures.contains(id)
                || self.launches[id]?.session.map { sid in self.sessions[sid].map { $0.summary.status != .closed } ?? false } == true
        }
        let evictable = ended.filter { !inUse($0) }.sorted { endedOrder[$0, default: 0] < endedOrder[$1, default: 0] }
        for id in evictable.prefix(max(0, evictable.count - Self.keptEnded)) {
            launches[id] = nil
            endedOrder[id] = nil
            inferred.remove(id)
        }
    }

    private func sentLaunch(_ commandID: String) {
        if !sentLaunches.contains(commandID) { sentLaunches = Array((sentLaunches + [commandID]).suffix(20)) }
    }

    /// A launch.* notice: a failed stop, or one that has since worked.
    private func launchNotice(_ code: String, _ launch: String?) {
        guard let launch else { return }
        switch code {
        case "launch.stop_failed":
            stopFailures.insert(launch)
        case "launch.stopped":
            stopFailures.remove(launch)
            for notice in hostNotices where notice.launch == launch { dismissNotice(notice.id) }
        default:
            break
        }
    }

    /// A launch a `launch.updated` names: one this device sent is its own, also when the
    /// answer never came; for the unanswered one, the update is the Mac's answer.
    private func claim(_ launch: Launch) {
        guard let command = launch.commandID, sentLaunches.contains(command) || command == unansweredLaunch?.commandID
        else { return }
        if !startedHere.contains(launch.id) { startedHere = Array((startedHere + [launch.id]).suffix(100)) }
        if command == unansweredLaunch?.commandID {
            giveDraft(unansweredLaunch?.request.draft, of: launch.id)
            unansweredLaunch = nil
            settledLaunch = SettledLaunch(commandID: command, launch: launch.id)
        }
    }

    private func applyLaunch(_ launch: Launch) {
        claim(launch)
        // Replayed history can't make a launch active: the welcome's snapshot is newer for
        // one it lists, and one it doesn't list has ended since.
        if replaying, launch.active, !startedSinceWelcome.contains(launch.id) {
            let known = launches[launch.id] != nil || welcomedLaunches.contains(launch.id)
                || startedHere.contains(launch.id) || settledLaunch?.launch == launch.id
            if launch.state == .bound, known { replayedBound[launch.id] = launch }
            return
        }
        replayedBound[launch.id] = nil
        let wasInferred = inferred.contains(launch.id)
        overrule(launch.id)
        if launch.state == .failed, unseenHere(launch.id), launches[launch.id]?.state != .failed || wasInferred {
            unseenFailureRecords[launch.id] = UnseenFailure(launch)
        }
        launches[launch.id] = launch
        if !launch.active {
            endedSeen(launch.id)
            if !replaying { trimLaunches() }
        }
        settleCopies()
    }

    // MARK: What was sent with a launch

    /// Launches sent from here in this run of the app: what was written for each, until it is
    /// known to have started, or for the user to have back if it doesn't (the latest 8).
    private(set) var sentPrompts: [SentLaunch] = []

    struct SentLaunch {
        /// The launch, once the Mac answered.
        var id: String?
        var commandID: String
        var request: LaunchRequest
    }

    func keep(_ request: LaunchRequest, of id: String? = nil, commandID: String) {
        sentPrompts.removeAll { $0.commandID == commandID }
        sentPrompts = Array((sentPrompts + [SentLaunch(id: id, commandID: commandID, request: request)]).suffix(8))
        // The images of a launch that failed, and can't be asked for again any more, go too.
        for id in openedDrafts.keys where launches[id]?.state == .failed && sentRequest(id) == nil {
            openedDrafts[id] = nil
        }
    }

    /// What was written before a conversation was opened to be read, by its launch, until its session
    /// is here (`giveDrafts`).
    private var openedDrafts: [String: (text: String, images: [ImageChip])] = [:]

    /// The launches whose text was taken, by whichever answer came first.
    private var draftsTaken: Set<String> = []

    /// The Mac opened the conversation as launch `id`: what was written goes to its composer, the
    /// text once.
    func giveDraft(_ text: String?, of id: String, images: ImageDraft? = nil) {
        guard let text else { return }
        let first = draftsTaken.insert(id).inserted
        let chips = images?.handOver() ?? []
        let waiting = openedDrafts[id]
        let written = (text: waiting?.text ?? (first ? text : ""), images: (waiting?.images ?? []) + chips)
        guard !written.text.isEmpty || !written.images.isEmpty else { return }
        openedDrafts[id] = written
        giveDrafts()
    }

    /// Launch `id` opened a conversation to be read: what was written with it was taken here.
    func conversationRead(_ id: String) -> Bool { draftsTaken.contains(id) }

    private func giveDrafts() {
        for (id, written) in openedDrafts {
            guard let sid = launches[id]?.session, let session = sessions[sid] else { continue }
            openedDrafts[id] = nil
            if !written.text.isEmpty, session.draft.trimmingCharacters(in: .whitespacesAndNewlines) != written.text {
                session.draft = session.draft.appending(dictation: written.text)
            }
            session.images.take(written.images, for: self)
        }
    }

    /// What was asked for with launch `id`, which failed: for New Session to begin from. Nil when
    /// nothing was written with it, but for a copy.
    func failedRequest(_ id: String) -> LaunchRequest? {
        guard launches[id]?.state == .failed, let request = sentRequest(id)?.request else { return nil }
        let written = !request.prompt.isEmpty || !request.attachments.isEmpty || request.draft?.isEmpty == false
            || openedDrafts[id]?.images.isEmpty == false
        return written || request.copy ? request : nil
    }

    private func sentRequest(_ id: String) -> SentLaunch? {
        let command = launches[id]?.commandID
        return sentPrompts.first { $0.id == id || command != nil && $0.commandID == command }
    }

    /// The failed launch whose request New Session has, to change, and the launch last sent for it.
    /// Kept while the lock closes the form.
    private var changing: (launch: String, sent: String?)?

    /// New Session sent what it has as `commandID`.
    func sent(form commandID: String) { changing?.sent = commandID }

    /// Whether launch `commandID` is what New Session has: not an earlier one, unanswered until now,
    /// while it changes a failed launch's request.
    func isForm(_ commandID: String) -> Bool { changing == nil || changing?.sent == commandID }

    /// New Session is done with the request it had to change: the Mac took it (`taken`), and what
    /// was kept of the failed launch goes, or it was given up.
    func changed(taken: Bool) {
        if taken, let changing { openedDrafts[changing.launch] = nil }
        changing = nil
    }

    /// Puts what was asked for with launch `id`, which failed, in New Session.
    func change(failed id: String) {
        guard let request = failedRequest(id), let sent = sentRequest(id) else { return }
        // Images written for a conversation to be read weren't sent: the form has them as they
        // are. They stay here too, for the next try, until one is taken (`changed`).
        if let waiting = openedDrafts[id], !waiting.images.isEmpty {
            let form = launchDraft ?? LaunchForm()
            form.images.take(waiting.images.filter { chip in !form.images.chips.contains { $0.id == chip.id } }, for: self)
            launchDraft = form
        }
        if changing?.launch != id { changing = (id, nil) }
        // Its images went with the launch: they are uploaded anew.
        settledLaunch = SettledLaunch(commandID: sent.commandID, request: request, attachmentsRefused: true)
        changeRequest = true
    }

    /// Settles the copies sessions wait for (`SessionModel.copying`), as their launches went.
    func settleCopies() {
        giveDrafts()
        for session in sessions.values {
            if session.copying == nil, let sent = session.sentCopy,
               let launch = launches.values.first(where: { $0.commandID == sent.commandID }) {
                // The Mac took it, though its answer was lost.
                session.wait(for: launch.id)
            }
            guard let copying = session.copying, let launch = launches[copying.launch] else { continue }
            switch launch.state {
            case .starting: break
            case .bound: session.copied()
            default:
                session.notCopied(launch.reason?.userText ?? String(localized: "It isn't running on the Mac any more."))
                // Said by the session that waited.
                sawFailure(launch.id)
            }
        }
    }

    // MARK: Commands

    struct CommandFailed: Error, CustomStringConvertible, LocalizedError {
        var code: String?
        var message: MacText?
        /// What the refusal says besides (`bad_offset`'s `received`).
        var data: JSONValue? = nil
        /// For the log.
        var description: String { message?.english ?? code ?? "refused" }
        /// What the user is told: by the code, with the Mac's own words when they add something.
        var errorDescription: String? {
            // Words that say all there is, in the Mac's own terms.
            if let message, let said = message.code, Self.standalone.contains(said) { return message.userText }
            guard let known else {
                return message.map { String(localized: "The Mac refused: \($0.userText)") }
                    ?? code.map { String(localized: "The Mac refused (\($0)).") } ?? String(localized: "The Mac refused.")
            }
            return detail.map { known + "\n(" + $0 + ")" } ?? known
        }

        /// The Mac's words, unless they say what the code says already.
        var detail: String? {
            guard let message, !message.english.isEmpty else { return nil }
            if let code, let said = message.code, Self.stock[code]?.contains(said) == true { return nil }
            return message.userText
        }

        /// The texts (by their codes) the Mac gives with each code that say no more than
        /// `known` does.
        private static let stock: [String: Set<String>] = [
            "no_session": ["unknown_session", "unknown_launch"],
            "rc_off": ["session_rc_off"],
            "unsynced": ["unsynced"],
            "stale": ["stale"],
            "old_epoch": ["reconnected_since_sent", "reconnected_since_answered"],
            "newer_turn": ["newer_turn"],
            "old_turn": ["old_turn"],
            "stopped": ["stopped_since_sent"],
            "not_latest": ["newer_approval"],
            "closed": ["request_closed"],
            "handed_back": ["answer_at_pc", "wait_ended", "request_gone"],
            "unsupported": ["unknown_command"],
            "outdated": ["app_too_old", "mac_too_old"],
            "at_mac": ["open_at_mac"],
        ]

        /// The texts (by their codes) the Mac gives that are shown as they are, whatever the
        /// code: they say why and what to do.
        private static let standalone: Set<String> = [
            "busy_releasing", "mac_working", "mac_changed", "mac_not_closable", "mac_suspended",
            "take_over_too_late", "codex_open_in_app",
        ]

        private var known: String? {
            switch code {
            case "no_session": String(localized: "The Mac doesn't know this session any more.")
            case "rc_off": String(localized: "This session has ended.")
            case "unsynced": String(localized: "The Mac is still checking this session. Try again in a moment.")
            case "stale": String(localized: "It took too long to reach the Mac. Try again.")
            case "old_epoch": String(localized: "This session was resumed since. Try again.")
            case "newer_turn": String(localized: "A newer turn started at the Mac after the message you answered.")
            case "old_turn": String(localized: "That turn has already ended.")
            case "stopped": String(localized: "The turn was stopped from this device after this was sent.")
            case "queue_full": String(localized: "Too many instructions wait in this session already.")
            case "not_latest": String(localized: "A newer approval request has taken this one's place.")
            case "closed": String(localized: "This request is no longer open.")
            case "handed_back": String(localized: "This request went back to the Mac. Answer it at the Mac.")
            case "at_mac": String(localized: "This conversation is open at the Mac. Close it there to continue here.")
            case "too_large": String(localized: "Too long to send.")
            // This app's own: the Mac took a launch, and its answer names none.
            case "bad_response": String(localized: "The Mac didn't say which launch it started.")
            case "not_paired", "not_allowed": String(localized: "The Mac doesn't allow that from this device.")
            // A command this app has that the Mac's denrei doesn't yet.
            case "unsupported": String(localized: "Update Denrei for Mac to do this from this device.")
            // Sealed in a revision the Mac doesn't speak.
            case "outdated":
                message?.code == "app_too_old"
                    ? String(localized: "Update Denrei on this iPhone.") : String(localized: "Update Denrei for Mac.")
            default: nil
            }
        }
    }

    /// Sends a command and waits for its result; throws when it fails or the connection ends.
    /// A retry with the same `commandID` gets the same result, and isn't run again.
    /// `allowed` is asked right before the channel seals it (once there is room, and its
    /// turn has come): without it, nothing is sent (`NotSent`). `handedOff` is called once
    /// it was: a command that failed without it was never sent.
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
        if case .launchStart = op, let rid = command.id, commandID == unansweredLaunch?.commandID {
            launchAttempts[rid] = commandID
        }
        let result: CommandResult
        do {
            result = try await send(json: { json }, id: command.id ?? command.commandID, claim: {
                guard allowed() else { return false }
                handedOff()
                if case .launchStart = op { self.sentLaunch(commandID) }
                return true
            })
        } catch is Skipped {
            throw NotSent()
        }
        guard result.ok else { throw CommandFailed(code: result.code, message: result.message, data: result.data) }
        return result
    }

    /// Sends a command as JSON, whose `id` is `id`, and waits for its result, ok or not. The
    /// JSON is taken when the command's turn comes, and is to be the same when the channel
    /// is about to seal it, with `claim` true; otherwise nothing is sent (`Skipped`).
    private func send(
        json: @escaping @MainActor () -> Data?, id: String, claim: @escaping @MainActor () -> Bool = { true },
        written: @escaping @MainActor () -> Void = {}
    ) async throws -> CommandResult {
        #if DEBUG
        if let demoChannel, state == .online {
            return try await withCheckedThrowingContinuation { (c: CheckedContinuation<CommandResult, any Error>) in
                guard let data = json(), claim() else { return c.resume(throwing: Skipped()) }
                attempts += 1
                pending[id] = (attempts, c)
                written()
                demoChannel(data)
            }
        }
        #endif
        guard let session, state == .online else { throw ConnectionError.notConnected }
        return try await withCheckedThrowingContinuation { (c: CheckedContinuation<CommandResult, any Error>) in
            attempts += 1
            let attempt = attempts
            pending[id] = (attempt, c)
            // After the previous command, so a Stop never overtakes an instruction sent before it.
            let previous = lastSend
            let sending = Task {
                defer { if self.sends[id]?.attempt == attempt { self.sends[id] = nil } }
                await previous?.value
                // Given up meanwhile (timed out, or the connection stopped): not sent.
                guard self.pending[id]?.attempt == attempt else { return }
                guard let data = json() else {
                    self.pending.removeValue(forKey: id)?.waiter.resume(throwing: Skipped())
                    return
                }
                do {
                    // Asked again once the channel can take it: waiting for room, or for a
                    // move to another transport, may take a while.
                    let sent = try await session.send(json: data, if: { @MainActor [weak self] in
                        guard let self, self.pending[id]?.attempt == attempt, json() == data else { return false }
                        return claim()
                    })
                    guard sent else {
                        guard self.pending[id]?.attempt == attempt else { return }
                        self.pending.removeValue(forKey: id)?.waiter.resume(throwing: Skipped())
                        return
                    }
                    written()
                } catch {
                    guard self.pending[id]?.attempt == attempt else { return }
                    self.pending.removeValue(forKey: id)?.waiter.resume(throwing: error)
                }
            }
            lastSend = sending
            sends[id] = (attempt, sending)
            Task {
                try? await Task.sleep(for: Self.resultTimeout)
                // This try's, not a later one's of the same command.
                guard self.pending[id]?.attempt == attempt else { return }
                self.pending.removeValue(forKey: id)?.waiter.resume(throwing: ConnectionError.timeout("the result"))
                // Still waiting for room on the channel: it doesn't go out after all.
                sending.cancel()
                if self.sends[id]?.attempt == attempt { self.sends[id] = nil }
            }
        }
    }

    private func failPending(_ error: any Error) {
        unpaired(false)
        // A send still waiting for room doesn't go out after its caller was told it failed.
        for (_, send) in sends { send.task.cancel() }
        sends.removeAll()
        let waiters = pending
        pending.removeAll()
        for (_, w) in waiters { w.waiter.resume(throwing: error) }
    }
}

#if DEBUG
extension HostConnection {
    /// Shows `messages` as if a Mac had sent them, with no connection (Demo.swift).
    func demo(_ messages: [Data] = [], path: ChannelPath? = nil, failed: ConnectionError? = nil) {
        for message in messages { handle(message) }
        self.path = path
        if let failed { state = .failed(explain(failed)) }
    }

    /// Shows a try under way for `seconds`, as far as `progress` (none: still looking for the
    /// Mac), through `hub` when given (Demo.swift).
    func demo(connecting progress: InternetProgress?, for seconds: TimeInterval, hub: String? = nil) {
        state = .connecting
        connectingSince = .now - seconds
        self.progress = progress
        triedHub = hub
    }

    /// Shows a failed try because `side` is too old (Demo.swift).
    func demo(outdated side: ConnectionError.Outdated) {
        outdated = side
        state = .failed(update(side))
    }

    /// Shows the channel running through `hub` (Demo.swift).
    func demo(throughHub hub: String) {
        path = .internet("relay")
        throughHub = hub
    }

    /// The channel is gone, and with it the answers still to come (tests).
    func demoDisconnected() {
        state = .offline
        path = nil
        failPending(ConnectionError.closed)
    }

    /// Shows the Mac not connected, with what its `welcome`s said kept (Demo.swift).
    func demoOffline() {
        state = .offline
        path = nil
    }
}
#endif

extension ChannelPath {
    /// For the log.
    var logged: String {
        switch self {
        case .local: "local network"
        case .internet(let pair): "internet, \(pair)"
        }
    }
}
