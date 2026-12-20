import CryptoKit
import DenreiKit
import Foundation
import Network
import UIKit

/// The app's state: this device's keys and the paired hosts with their connections.
@MainActor
@Observable
final class AppModel: PushHosts {
    private(set) var hosts: [HostConnection] = []
    /// A pairing link opened from outside the app (a URL or a pasted link).
    var pendingLink: String?
    /// A host to show, such as one just paired.
    var openHost: String?
    /// A session to show, from a notification: its host's sessions open it once it is
    /// listed, showing until then what the notification's verified record holds.
    var openSession: OpenTarget?
    /// APNs, the gateway binding and the push addresses.
    let push: PushService
    /// Notifications: the permission, the actions and the device outbox.
    let notifier: Notifier
    /// The internet path, when the build has a gateway: offers go out through it.
    let internet: InternetPath?
    /// The Live Activities of this device's sessions.
    let liveActivities = LiveActivities()
    /// Keeps the app running in the background while Macs are kept connected.
    let stay = StayConnected()
    /// Instructions shared from other apps that won't be sent, until discarded.
    var failedShares: [SharedInstruction] = []
    /// A Mac removed this device, or one is left to remove this device there: told in the
    /// list until dismissed.
    var removalNotice: String?
    /// The Macs this device unpaired itself from that haven't acknowledged it yet: the list
    /// says so, with a way to stop trying.
    private(set) var unpairing: [PendingUnpairing] = []
    /// Tells those Macs on the local network.
    let unpairDelivery: UnpairDelivery

    private var keys: DeviceKeys?
    private var active = false
    /// The app's scene is active: events on screen are seen (`app.state`), unless the
    /// app's lock screen covers them.
    private var shown = false
    private var locked = false
    private let store: HostStore
    private let identity: @MainActor () throws -> DeviceKeys
    /// Watches the network while the app is active.
    private var monitor: NWPathMonitor?
    private var network: (satisfied: Bool, interfaces: [String])?
    /// The Mac whose screens are open: its sessions, or one of them, a launch. The app
    /// connects to a Mac only while it is wanted (`wanted(_:)`), not to every paired one.
    var shownHost: String? {
        didSet {
            guard let shownHost, shownHost != oldValue else { return }
            // Opening a Mac asks to connect to it: it stays connected, in the background too,
            // until the user closes the connection.
            keep(shownHost)
            want(shownHost)
        }
    }
    /// The Macs the user opened or connected to: kept connected, in the background too
    /// (`stay`), until they close the connection.
    private(set) var kept: Set<String> = []
    /// Macs whose connection the user closed, until they open or connect to one again: not
    /// connected for being shown or the only Mac either (`wanted(_:)`).
    private(set) var closed: Set<String> = []

    init(
        push: PushService = PushService(), store: HostStore = .standard, notifier: Notifier = Notifier(),
        identity: @escaping @MainActor () throws -> DeviceKeys = DeviceIdentity.load
    ) {
        self.push = push
        self.notifier = notifier
        self.store = store
        self.identity = identity
        internet = push.offers.map { InternetPath(post: $0) }
        unpairDelivery = UnpairDelivery(push: push)
        loadKeys()
        if let keys {
            hosts = store.load().map { connection(for: $0, keys: keys) }
        } else {
            store.excludeFromBackup()
        }
        push.model = self
        unpairDelivery.model = self
        push.unpairings.changed = { [weak self] in self?.unpairingsChanged() }
        liveActivities.model = self
        stay.statuses = { [weak self] in
            guard let self else { return [:] }
            return Dictionary(uniqueKeysWithValues: hosts.filter { kept.contains($0.id) }.map {
                ($0.id, StayConnected.Status(mac: $0.hostName, online: $0.state == .online))
            })
        }
        stay.ended = { [weak self] in self?.letGo() }
        stay.inBackground = { [weak self] in self?.active == false }
        push.activityAcked = { [weak self] host, activity, gen in
            self?.liveActivities.acked(host: host, activity: activity, gen: gen)
        }
        push.stepped = { [weak self] in
            self?.liveActivities.retry()
            self?.shareSessions()
        }
        // Quiet hours go to the Macs as local times with this offset: a new time zone or a
        // daylight saving change sends them again.
        for name in [Notification.Name.NSSystemTimeZoneDidChange, UIApplication.significantTimeChangeNotification] {
            _ = NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.preferencesChanged() }
            }
        }
    }

    #if DEBUG
    /// Shows `hosts` in place of the paired ones, which stay as stored (Demo.swift).
    func demo(_ hosts: [HostConnection]) { self.hosts = hosts }
    #endif

    private func loadKeys() {
        do {
            keys = try identity()
            if let keys, SharedPaths.deviceID != keys.id { SharedPaths.deviceID = keys.id }
        } catch {
            Log.shared.add("cannot load the device keys: \(error)")
        }
    }

    func deviceKeys() throws -> DeviceKeys {
        if keys == nil { loadKeys() }
        guard let keys else { throw ConnectionError.unexpected(ConnectionError.Reason.noKeys) }
        return keys
    }

    func boxKey() throws -> P256.KeyAgreement.PrivateKey? {
        try DeviceIdentity.boxKey()
    }

    var internetAnswers: InternetAnswers? { internet?.answers }

    func host(_ id: String) -> HostConnection? {
        hosts.first { $0.id == id }
    }

    // MARK: Foreground and background

    func becameActive() {
        active = true
        shown = true
        watchNetwork()
        // What the share extension left counts in which Macs are wanted.
        takeShares()
        // Back to kept Macs: they go on in the background again.
        if !kept.isEmpty { stay.begin(asked: false) }
        for h in hosts {
            if wanted(h) { h.start() }
            // A channel still open (the app was only briefly away): it shows events again.
            h.tellForeground()
        }
        push.becameActive()
        unpairingsChanged()
        unpairDelivery.start()
    }

    /// The scene is covered but the app still runs: each Mac counts it out of the foreground
    /// until it is active again.
    func becameInactive() {
        guard shown else { return }
        shown = false
        for h in hosts { h.tellForeground() }
    }

    /// The app's own lock screen went up or down.
    func setLocked(_ locked: Bool) {
        guard locked != self.locked else { return }
        self.locked = locked
        for h in hosts { h.tellForeground() }
    }

    func enteredBackground() {
        active = false
        shown = false
        // This device's push addresses are renewed in the background too.
        PushRefresh.schedule(push)
        // The extensions see the sessions as they were last.
        shareSessions()
        let staying = stay.keeping ? kept : []
        if staying.isEmpty {
            monitor?.cancel()
            monitor = nil
            network = nil
        }
        unpairDelivery.stop()
        // Each Mac is told the app left the foreground, so alerts reach it again, and the
        // channel lets its transport go, kept to be resumed when the app comes back: in the
        // time iOS gives a suspending app. The kept Macs stay connected while the continued
        // processing task runs.
        let closing = hosts.compactMap { h -> Task<Void, Never>? in
            guard !staying.contains(h.id) else {
                h.tellForeground()
                // What waits in its outbox goes now, as it would on closing.
                h.flushOutbox()
                return nil
            }
            return h.stop(sendOutbox: true, keep: true)
        }
        if !closing.isEmpty {
            let task = BackgroundTask(name: "denrei.close")
            Task {
                for c in closing { await c.value }
                task.end()
            }
        }
        push.enteredBackground()
    }

    /// The task that kept Macs connected ended: in the background, they go as the others did
    /// when the app left the foreground.
    private func letGo() {
        guard !active else { return }
        monitor?.cancel()
        monitor = nil
        network = nil
        let closing = hosts.compactMap { $0.stop(sendOutbox: true, keep: true) }
        guard !closing.isEmpty else { return }
        let task = BackgroundTask(name: "denrei.close")
        Task {
            for c in closing { await c.value }
            task.end()
        }
    }

    /// Gives the internet path the interfaces in the order `NWPathMonitor` reports them (the
    /// one in use first), and tells the connections when the network changes.
    private func watchNetwork() {
        guard monitor == nil else { return }
        let monitor = NWPathMonitor()
        monitor.pathUpdateHandler = { [weak self] path in
            let satisfied = path.status == .satisfied
            let interfaces = path.availableInterfaces.map(\.name)
            Task { @MainActor in self?.networkChanged(satisfied: satisfied, interfaces: interfaces) }
        }
        monitor.start(queue: DispatchQueue(label: "denrei.network"))
        self.monitor = monitor
    }

    private func networkChanged(satisfied: Bool, interfaces: [String]) {
        guard active || stay.keeping else { return }
        let before = network
        network = (satisfied, interfaces)
        internet?.setInterfaces(interfaces)
        // The first report is how the network is now; so is a repeat of the last one.
        guard let before, before.satisfied != satisfied || before.interfaces != interfaces else { return }
        Log.shared.add("network: \(satisfied ? "up" : "down"), \(interfaces.joined(separator: " "))")
        guard satisfied else { return }
        for h in hosts { h.networkChanged(interfaces: before.interfaces != interfaces) }
        unpairDelivery.poke()
    }

    /// The user changed the notification preferences: each connected Mac gets them now,
    /// the others on their next channel.
    func preferencesChanged() {
        // They go only over a channel: a Mac not connected to gets them when it is opened.
        for h in hosts { h.sendPreferences() }
        liveActivities.preferencesChanged()
    }

    // MARK: Which Macs to connect to

    /// Whether the app connects to `host`: it is the only Mac, its screens are open, or the
    /// user opened or connected to it (`kept`), unless they closed its connection since; or
    /// the user sent it something that waits for a channel (commands in
    /// the outbox that may still go, a share). Each try over the internet costs pushes, so
    /// the other Macs wait until they are opened, and what else waits for them (notification
    /// preferences, a Live Activity's end) goes on their next channel.
    func wanted(_ host: HostConnection) -> Bool {
        let now = Date.now.unixMilliseconds
        return connects(host)
            || notifier.outbox.entries(host: host.id).contains { !$0.stale(nowMS: now) }
            || SharedPaths.shares.entries.contains {
                $0.host == host.id && $0.failure == nil && now - $0.created <= OutboxEntry.staleAfter
            }
    }

    /// Whether the app connects to `host` of the user's accord: it is the only Mac, its
    /// screens are open, or the user opened or connected to it, and they haven't closed its
    /// connection since. What `ConnectionButton` offers follows this.
    func connects(_ host: HostConnection) -> Bool {
        let open = hosts.count == 1 || shownHost == host.id || kept.contains(host.id)
        return open && !closed.contains(host.id)
    }

    /// The user asked to connect to `id` (its row, or its screen): as opening it, it is kept
    /// connected, and one waiting to try again tries now.
    func connect(_ id: String) {
        // Gone meanwhile (a menu's action after the Mac was removed): nothing to keep.
        guard let connection = host(id) else { return }
        keep(id)
        guard active else { return }
        connection.connectNow()
    }

    /// `id` is kept connected, in the background too, until the user closes the connection.
    private func keep(_ id: String) {
        closed.remove(id)
        kept.insert(id)
        if active { stay.begin(asked: true) }
    }

    /// The user closed the connection to `id`: it isn't connected again, in the foreground
    /// or the background, until they open it or connect to it, or send it something.
    func closeConnection(_ id: String) {
        closed.insert(id)
        kept.remove(id)
        if kept.isEmpty { stay.end() }
        host(id)?.stop(sendOutbox: true)
    }

    /// Connects to the Mac `id` when the app is in the foreground and it is wanted: it was
    /// opened, or something for it waits. It stays connected until the app goes to the
    /// background, or longer if it is kept (`kept`).
    func want(_ id: String) {
        guard active, let connection = host(id), wanted(connection) else { return }
        connection.start()
    }

    // MARK: Pairing

    struct SaveFailed: LocalizedError {
        var errorDescription: String? { String(localized: "Couldn't save the paired Mac.") }
    }

    /// Adds (or replaces) a host after pairing, and connects to it. A host paired again
    /// keeps what its stored copy knows that is newer than the (possibly delayed) answer.
    /// Throws if it can't be stored: then nothing changes, and it isn't connected to (its
    /// first channel would acknowledge an address this device hasn't kept).
    func add(_ paired: PairedHost) throws {
        guard let keys else { throw ConnectionError.unexpected(ConnectionError.Reason.noKeys) }
        var paired = paired
        let old = host(paired.id.text)
        if let old { paired = old.host.pairedAgain(as: paired) }
        let connection = connection(for: paired, keys: keys)
        let before = hosts
        hosts = hosts.filter { $0 !== old } + [connection]
        guard save() else {
            hosts = before
            Log.shared.add("cannot store the paired Mac \(paired.id.text.prefix(6))")
            throw SaveFailed()
        }
        old?.stop()
        // Paired again: the Mac forgot this device's activities, which are given again.
        if old != nil { liveActivities.pairedAgain(host: connection.id) }
        openHost = connection.id
        notifier.paired()
        // The new enrollment holds none of this device's addresses: they are issued anew and
        // given to it over the first channel (or by push).
        push.paired(host: paired.id)
        if active { connection.start() }
        push.tick()
    }

    /// A host the Mac paired that this device doesn't keep (the user cancelled as the Mac
    /// confirmed, or it couldn't be stored): unpaired again, so the Mac drops it too.
    func unpairStray(_ paired: PairedHost) {
        // Paired again and kept meanwhile: not this one's to undo.
        guard host(paired.id.text) == nil else { return }
        Log.shared.add("unpairing a Mac paired but not kept \(paired.id.text.prefix(6))")
        push.unpair(paired)
        unpairDelivery.poke()
    }

    /// Another paired Mac whose name reads the same as `paired`'s (ignoring case, accents,
    /// width and spaces). The name is the Mac's to choose, so a stranger's Mac
    /// may take one already in the list: pairing warns before adding it.
    func namesake(of paired: PairedHost) -> HostConnection? {
        namesake(id: paired.id.text, name: paired.name)
    }

    /// Another paired Mac than `id` whose name reads the same as `name`.
    func namesake(id: String, name: String) -> HostConnection? {
        let name = Self.comparable(name)
        return hosts.first { $0.id != id && Self.comparable($0.hostName) == name }
    }

    private static func comparable(_ name: String) -> String {
        name.folding(options: [.caseInsensitive, .diacriticInsensitive, .widthInsensitive], locale: nil)
            .filter { !$0.isWhitespace }
    }

    /// Opens a session of a paired host (from a Live Activity or a widget).
    func open(host: String, session: String) {
        guard self.host(host) != nil else { return }
        openSession = OpenTarget(host: host, session: session)
        openHost = host
    }

    /// Forgets a host (Forget): it goes from the list at once, and the Mac is told, so it
    /// drops this device too: on the channel if one is open, or else by push and on the
    /// local network until it acknowledges (`PushService.unpair`, `UnpairDelivery`).
    func remove(_ connection: HostConnection) {
        guard hosts.contains(where: { $0 === connection }) else { return }
        let online = connection.state == .online
        push.unpair(connection.host, onChannel: online)
        drop(connection, stopping: !online)
        guard online else {
            unpairDelivery.poke()
            return
        }
        let (id, enrollment) = (connection.host.id, connection.host.enrollment)
        unpairDelivery.hold(id.text)
        Task { [weak self] in
            let acked = await connection.sendUnpaired(still: { [weak self] in
                await self?.stillTelling(id.text, enrollment) ?? false
            })
            connection.stop()
            if acked {
                self?.push.unpairAcknowledged(host: id, enrollment: enrollment)
            } else {
                self?.push.channelFailed(host: id, enrollment: enrollment)
            }
            self?.unpairDelivery.release(id.text)
        }
    }

    /// The user stops trying to tell a Mac this device unpaired itself from: what was kept
    /// for it goes (its keys and address, what finds it), and the list says how to remove
    /// this device at the Mac.
    func stopUnpairing(_ id: String) {
        guard let record = push.unpairings.record(for: id), record.kind == .telling else { return }
        push.unpairings.remove(id)
        Log.shared.add("unpairing: stopped telling the Mac \(id.prefix(6))")
        removalNotice = String(localized: "\(record.host.name) wasn't told. To remove this device there too, choose Devices… in the denrei menu on the Mac, and revoke it.")
    }

    /// Whether this device is still to tell the Mac `id` it unpaired itself from
    /// `enrollment`: not stopped, nor past its time, nor paired again.
    private func stillTelling(_ id: String, _ enrollment: Int64?) -> Bool {
        guard let record = push.unpairings.record(for: id), host(id) == nil else { return false }
        return record.kind == .telling && record.host.enrollment == enrollment && !record.expired(now: unixNow())
    }

    private func unpairingsChanged() {
        let pending = push.unpairings.all.filter { $0.kind == .telling }.map { PendingUnpairing(id: $0.id, name: $0.host.name) }
        if pending != unpairing { unpairing = pending }
    }

    /// The Mac removed this device: it goes from the list, and the user is told. False if
    /// the list without it couldn't be saved.
    @discardableResult
    func removedByHost(_ connection: HostConnection) -> Bool {
        guard hosts.contains(where: { $0 === connection }) else { return false }
        let text = String(localized: "\(connection.hostName) removed this device. To use it from here again, pair it again.")
        let saved = drop(connection)
        removalNotice = text
        Task { await notifier.tell(text, opening: nil) }
        return saved
    }

    /// Drops a host from this device, telling it nothing. False if the list without it
    /// couldn't be saved.
    @discardableResult
    private func drop(_ connection: HostConnection, stopping: Bool = true) -> Bool {
        if stopping { connection.stop() }
        hosts.removeAll { $0 === connection }
        let saved = save()
        push.forget(host: connection.host.id)
        Task { [id = connection.host.id] in await ImageCache.shared.forget(host: id) }
        liveActivities.forget(host: connection.id)
        // What it held for a launch goes with it.
        connection.unansweredLaunch = nil
        connection.settledLaunch = nil
        connection.forgetLaunches()
        // What was shared to it won't go.
        shareSessions()
        if shownHost == connection.id { shownHost = nil }
        kept.remove(connection.id)
        closed.remove(connection.id)
        if kept.isEmpty, stay.keeping {
            stay.end()
            // In the background, nothing keeps the app running now: the others go too.
            letGo()
        }
        // The one left is the only Mac.
        for h in hosts { want(h.id) }
        return saved
    }

    private func connection(for host: PairedHost, keys: DeviceKeys) -> HostConnection {
        let connection = HostConnection(host: host, keys: keys)
        connection.internet = internet
        // The discovery key changes when the Mac revokes another device: keep the latest.
        connection.hostChanged = { [weak self] in self?.save() ?? false }
        connection.pendingAddress = { [weak self, weak connection] in
            guard let self, let connection else { return nil }
            return push.pendingAddress(for: connection.host)
        }
        connection.pendingStartAddress = { [weak self, weak connection] in
            guard let self, let connection else { return nil }
            return push.pendingStartAddress(for: connection.host)
        }
        connection.sessionLaunchedHere = { [weak self, weak connection] session in
            guard let self, let connection else { return }
            liveActivities.start(session, on: connection)
        }
        connection.caughtUpHook = { [weak self] in
            self?.liveActivities.retry()
            self?.shareSessions()
        }
        connection.lateResult = { [weak self, weak connection] result in
            guard let self, let connection else { return false }
            return liveActivities.late(result, host: connection.id)
        }
        connection.needsYouChanged = { [weak self] in self?.shareSessions() }
        connection.stillWanted = { [weak self, weak connection] in
            guard let self, let connection else { return false }
            return wanted(connection)
        }
        connection.promptSentHere = { [weak self, weak connection] session in
            guard let self, let connection else { return }
            liveActivities.start(session, on: connection)
        }
        connection.sharedNotSent = { [weak self, id = connection.id] session, text in
            guard let self else { return }
            failedShares = SharedPaths.shares.entries.filter { $0.failure != nil }
            Task { await self.notifier.tell(text, opening: OpenTarget(host: id, session: session)) }
        }
        connection.removedByHost = { [weak self, weak connection] onChannel in
            guard let self, let connection else { return }
            // On the channel, the Mac's `unpaired` was acknowledged there; an `rtc.reject`
            // is answered by push.
            push.removedByHost(connection, acknowledged: onChannel)
        }
        connection.reenrolled = { [weak self, weak connection] in
            guard let self, let connection else { return }
            // Paired again without this device keeping it (it couldn't be stored): the Mac's
            // new enrollment holds none of its addresses nor activities, which go again.
            Log.shared.add("host \(connection.id.prefix(6)): paired again at the Mac; giving it this device's addresses again")
            push.paired(host: connection.host.id)
            liveActivities.pairedAgain(host: connection.id)
            push.tick()
        }
        connection.addressesAcked = { [weak self, weak connection] acks in
            guard let self, let connection else { return }
            push.acknowledged(host: connection.host.id, acks)
        }
        connection.outbox = notifier.outbox
        connection.outboxSettled = { [weak self] entry, result in
            guard let self else { return }
            Task { await self.notifier.settled(entry, result) }
        }
        connection.approvalResolved = { [weak self, id = connection.id] session, n in
            self?.notifier.resolved(host: id, session: session, n: n)
        }
        connection.foreground = { [weak self] in
            guard let self else { return false }
            return shown && !locked
        }
        let id = connection.id
        connection.preferences = { (Settings.shared.prefsToSend(), Settings.shared.prefsSent(to: id)) }
        connection.preferencesStored = { Settings.shared.setPrefsSent($0, to: id) }
        return connection
    }

    @discardableResult
    private func save() -> Bool {
        store.save(hosts.map(\.host))
    }

    /// The device model identifier, such as `iPhone18,1`.
    static var model: String {
        var info = utsname()
        uname(&info)
        let machine = withUnsafeBytes(of: &info.machine) { raw in
            String(decoding: raw.prefix { $0 != 0 }, as: UTF8.self)
        }
        return machine.isEmpty ? UIDevice.current.model : machine
    }
}

/// A Mac this device unpaired itself from that hasn't acknowledged it yet.
struct PendingUnpairing: Identifiable, Equatable {
    let id: String
    let name: String
}

/// Time to finish some work after the app moves to the background; ended when the work is
/// done or iOS runs out of time for it.
@MainActor
final class BackgroundTask {
    private var id: UIBackgroundTaskIdentifier = .invalid

    init(name: String) {
        id = UIApplication.shared.beginBackgroundTask(withName: name) { [weak self] in
            MainActor.assumeIsolated { self?.end() }
        }
    }

    func end() {
        guard id != .invalid else { return }
        UIApplication.shared.endBackgroundTask(id)
        id = .invalid
    }
}

/// A session that a notification opens: from the verified record of an alert, or from a
/// notification this app posted about one.
struct OpenTarget: Equatable {
    var host: String
    var session: String
    /// What the alert showed, to show until the Mac's own state is in.
    var record: AlertRecord?

    private static let key = "denrei-open"

    var userInfo: [AnyHashable: Any] { [Self.key: ["host": host, "session": session]] }

    init(host: String, session: String, record: AlertRecord? = nil) {
        self.host = host
        self.session = session
        self.record = record
    }

    /// From a notification this app posted (`Notifier.postedHere`): never from a remote one.
    init?(userInfo: [AnyHashable: Any]) {
        guard let fields = userInfo[Self.key] as? [String: String], let host = fields["host"],
              let session = fields["session"]
        else { return nil }
        self.init(host: host, session: session)
    }
}
