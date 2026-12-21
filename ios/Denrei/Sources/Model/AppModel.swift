import DenreiKit
import Foundation
import Network
import UIKit

/// The app's state: this device's keys and the paired hosts with their connections.
@MainActor
@Observable
final class AppModel: UnpairHosts {
    private(set) var hosts: [HostConnection] = []
    /// A pairing link opened from outside the app (a URL or a pasted link).
    var pendingLink: String?
    /// A host to show, such as one just paired.
    var openHost: String?
    /// A session to show, from the attention widget: its host's sessions open it once it is
    /// listed.
    var openSession: OpenTarget?
    /// The internet path, when the build has a gateway: offers go out through its relay.
    let internet: InternetPath?
    /// What was shared to a session, waiting for a channel to its Mac.
    let outbox: Outbox
    /// Keeps the app running in the background while Macs are kept connected.
    let stay = StayConnected()
    /// Instructions shared from other apps that won't be sent, until discarded.
    var failedShares: [SharedInstruction] = []
    /// Something to tell the user in the list until dismissed: a Mac removed this device,
    /// one is left to remove this device there, or a shared instruction wasn't done.
    var notice: String?
    /// The Macs this device unpaired itself from that haven't acknowledged it yet: the list
    /// says so, with a way to stop trying.
    private(set) var unpairing: [PendingUnpairing] = []
    /// What is kept to tell those Macs.
    let unpairings: Unpairings
    /// Tells those Macs, through the relay and on the local network.
    let unpairDelivery: UnpairDelivery

    private var keys: DeviceKeys?
    private var active = false
    private let store: HostStore
    private let identity: @MainActor () throws -> DeviceKeys
    /// Watches the network while the app is active.
    private var monitor: NWPathMonitor?
    private var network: (satisfied: Bool, interfaces: [String])?
    /// Every interface of the network is cellular, so no Mac can be on it: the connections
    /// don't wait for the local path before the internet path. It holds the latest report, of
    /// this activation or the one before, so the first try after coming back uses the last
    /// one seen; a stale value only starts the internet path early or late, never alone.
    private var noLocalNetwork = false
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
        store: HostStore = .standard, outbox: Outbox = Outbox(url: SharedPaths.outbox),
        unpairings: Unpairings = Unpairings(), relay: RelayClient? = AppModel.relay,
        identity: @escaping @MainActor () throws -> DeviceKeys = DeviceIdentity.load
    ) {
        self.store = store
        self.outbox = outbox
        self.unpairings = unpairings
        self.identity = identity
        var send: InternetPath.Send?
        if let relay {
            send = { message, grant, signer throws(RelayError) in
                try await relay.send(message, grant: grant, signer: signer)
            }
        }
        internet = send.map { InternetPath(send: $0) }
        unpairDelivery = UnpairDelivery(unpairings: unpairings, relay: send)
        loadKeys()
        if let keys {
            hosts = store.load().map { connection(for: $0, keys: keys) }
            // A Mac both listed and to be told of its removal: the app ended as it was
            // forgotten, before the list was saved. It stays, as the list says.
            for host in hosts where unpairings.record(for: host.id) != nil { unpairings.remove(host.id) }
        } else {
            store.excludeFromBackup()
        }
        unpairDelivery.model = self
        unpairings.changed = { [weak self] in self?.unpairingsChanged() }
        stay.ended = { [weak self] in self?.letGo() }
    }

    /// The relay of the build's gateway (`DenreiGatewayURL`); `nil` without one: then the app
    /// reaches its Macs on the local network only.
    static var relay: RelayClient? {
        let url = Bundle.main.object(forInfoDictionaryKey: "DenreiGatewayURL") as? String ?? ""
        guard !url.isEmpty else { return nil }
        do throws(RelayError) {
            return try RelayClient(base: url)
        } catch {
            Log.shared.add("the gateway's URL isn't valid: \(error.description)")
            return nil
        }
    }

    #if DEBUG
    /// Shows `hosts` in place of the paired ones, which stay as stored (Demo.swift).
    func demo(_ hosts: [HostConnection]) { self.hosts = hosts }
    #endif

    private func loadKeys() {
        do {
            keys = try identity()
        } catch {
            Log.shared.add("cannot load the device keys: \(error)")
        }
    }

    func deviceKeys() throws -> DeviceKeys {
        if keys == nil { loadKeys() }
        guard let keys else { throw ConnectionError.unexpected(ConnectionError.Reason.noKeys) }
        return keys
    }

    func host(_ id: String) -> HostConnection? {
        hosts.first { $0.id == id }
    }

    /// The hub `host` is linked to among the paired Macs, in the list's order
    /// (docs/spec/04-transport.md#through-a-hub). With `ignoringSwitch`, also while the user
    /// turned the link off: what the row's **Reach Through** names.
    func hub(for host: HostConnection, ignoringSwitch: Bool = false) -> PairedHost? {
        var target = host.host
        if ignoringSwitch { target.hubLinkOff = false }
        return HubLink.hub(for: target, among: hosts.map(\.host))
    }

    /// What the device knows of each Mac that could link `target` to a hub, for the log.
    private func noHubBecause(for target: PairedHost) -> String {
        if target.hubLinkOff { return "the link is off" }
        let mine = HubLink.addresses(of: target)
        let others = hosts.map(\.host).filter { $0.id != target.id }.map { h in
            "\(h.id.text.prefix(6)) hub \(h.hub) local-only \(h.localOnly) [\(HubLink.addresses(of: h).joined(separator: " "))]"
        }
        return "this Mac [\(mine.joined(separator: " "))]; " + others.joined(separator: "; ")
    }

    // MARK: Foreground and background

    func becameActive() {
        active = true
        watchNetwork()
        // What the share extension left counts in which Macs are wanted.
        takeShares()
        // Back to kept Macs: they go on in the background again.
        if !kept.isEmpty { stay.begin(asked: false) }
        for h in hosts where wanted(h) { h.start() }
        unpairingsChanged()
        unpairDelivery.start()
        Task { await refreshOutbox() }
    }

    func enteredBackground() {
        active = false
        // The extensions see the sessions as they were last.
        shareSessions()
        let staying = stay.keeping ? kept : []
        if staying.isEmpty {
            monitor?.cancel()
            monitor = nil
            network = nil
        }
        unpairDelivery.stop()
        // Each channel lets its transport go, kept to be resumed when the app comes back: in
        // the time iOS gives a suspending app. The kept Macs stay connected while the
        // continued processing task runs.
        let closing = hosts.compactMap { h -> Task<Void, Never>? in
            guard !staying.contains(h.id) else {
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
        monitor.pathUpdateHandler = { [weak self, weak monitor] path in
            let satisfied = path.status == .satisfied
            let interfaces = path.availableInterfaces.map(\.name)
            let cellularOnly = !path.availableInterfaces.isEmpty
                && path.availableInterfaces.allSatisfy { $0.type == .cellular }
            Task { @MainActor in
                // A report of a monitor already let go doesn't count.
                guard let self, let monitor, self.monitor === monitor else { return }
                self.networkChanged(satisfied: satisfied, interfaces: interfaces, cellularOnly: cellularOnly)
            }
        }
        monitor.start(queue: DispatchQueue(label: "denrei.network"))
        self.monitor = monitor
    }

    private func networkChanged(satisfied: Bool, interfaces: [String], cellularOnly: Bool) {
        guard active || stay.keeping else { return }
        noLocalNetwork = satisfied && cellularOnly
        for h in hosts { h.noLocalNetwork = noLocalNetwork }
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

    // MARK: Which Macs to connect to

    /// Whether the app connects to `host`: it is the only Mac, its screens are open, or the
    /// user opened or connected to it (`kept`), unless they closed its connection since; or
    /// the user shared something to it that waits for a channel (in the outbox, or still
    /// with the share extension). The other Macs wait until they are opened.
    func wanted(_ host: HostConnection) -> Bool {
        let now = Date.now.unixMilliseconds
        return connects(host)
            || outbox.entries(host: host.id).contains { !$0.stale(nowMS: now) }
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
    /// Throws if it can't be stored: then nothing changes, and it isn't connected to.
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
        // Not to be told it was unpaired: it holds this device again.
        unpairings.remove(paired.id.text)
        openHost = connection.id
        if active { connection.start() }
    }

    /// A host the Mac paired that this device doesn't keep (the user cancelled as the Mac
    /// confirmed, or it couldn't be stored): unpaired again, so the Mac drops it too.
    func unpairStray(_ paired: PairedHost) {
        // Paired again and kept meanwhile: not this one's to undo.
        guard host(paired.id.text) == nil else { return }
        Log.shared.add("unpairing a Mac paired but not kept \(paired.id.text.prefix(6))")
        unpairings.tell(paired)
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

    /// Opens a session of a paired host (from the attention widget).
    func open(host: String, session: String) {
        guard self.host(host) != nil else { return }
        openSession = OpenTarget(host: host, session: session)
        openHost = host
    }

    /// Forgets a host (Forget): it goes from the list at once, and the Mac is told, so it
    /// drops this device too: on the channel if one is open, or else through the relay and
    /// on the local network until it acknowledges (`UnpairDelivery`).
    func remove(_ connection: HostConnection) {
        guard hosts.contains(where: { $0 === connection }) else { return }
        let failed = String(localized: "\(connection.hostName) wasn't forgotten: the list of Macs couldn't be saved. Try again.")
        // What the Mac is to be told is stored first: a host gone from the list with no record
        // left would stay paired on the Mac.
        guard unpairings.tell(connection.host) else {
            unpairings.remove(connection.host.id.text)
            notice = failed
            return
        }
        // Kept after all if the list without it can't be saved: it would be back at the next
        // start, after the Mac dropped this device.
        guard store.save(hosts.filter { $0 !== connection }.map(\.host)) else {
            unpairings.remove(connection.host.id.text)
            notice = failed
            return
        }
        let online = connection.state == .online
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
                Log.shared.add("unpairing: the Mac \(id.text.prefix(6)) took this device's unpairing on the channel")
                self?.unpairings.settled(id.text, enrollment: enrollment)
            }
            self?.unpairDelivery.release(id.text)
        }
    }

    /// The user stops trying to tell a Mac this device unpaired itself from: what was kept
    /// for it goes (its keys and address, what finds it), and the list says how to remove
    /// this device at the Mac.
    func stopUnpairing(_ id: String) {
        guard let record = unpairings.record(for: id) else { return }
        unpairings.remove(id)
        Log.shared.add("unpairing: stopped telling the Mac \(id.prefix(6))")
        notice = String(localized: "\(record.host.name) wasn't told. To remove this device there too, choose Devices… in the denrei menu on the Mac, and revoke it.")
    }

    /// Whether this device is still to tell the Mac `id` it unpaired itself from
    /// `enrollment`: not stopped, nor past its time, nor paired again.
    private func stillTelling(_ id: String, _ enrollment: Int64?) -> Bool {
        guard let record = unpairings.record(for: id), host(id) == nil else { return false }
        return record.host.enrollment == enrollment && !record.expired(now: unixNow())
    }

    private func unpairingsChanged() {
        let pending = unpairings.all.map { PendingUnpairing(id: $0.id, name: $0.host.name) }
        if pending != unpairing { unpairing = pending }
    }

    /// The Mac removed this device: it goes from the list, and the user is told. False if
    /// the list without it couldn't be saved.
    @discardableResult
    func removedByHost(_ connection: HostConnection) -> Bool {
        guard hosts.contains(where: { $0 === connection }) else { return false }
        let text = String(localized: "\(connection.hostName) removed this device. To use it from here again, pair it again.")
        let saved = drop(connection)
        notice = text
        return saved
    }

    /// Drops a host from this device, telling it nothing. False if the list without it
    /// couldn't be saved.
    @discardableResult
    private func drop(_ connection: HostConnection, stopping: Bool = true) -> Bool {
        if stopping { connection.stop() }
        hosts.removeAll { $0 === connection }
        let saved = save()
        Task { [id = connection.host.id] in await ImageCache.shared.forget(host: id) }
        // What it held for a launch goes with it.
        connection.unansweredLaunch = nil
        connection.settledLaunch = nil
        connection.forgetLaunches()
        // What was shared to it won't go, nor to a pairing with it later.
        shareSessions()
        let (outbox, id) = (outbox, connection.id)
        Task { [weak self] in
            await Task.detached(priority: .utility) {
                for entry in outbox.entries(host: id) { _ = try? outbox.remove(entry.commandID) }
            }.value
            await self?.refreshOutbox()
        }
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
        connection.noLocalNetwork = noLocalNetwork
        connection.hub = { [weak self, weak connection] in
            guard let self, let connection else { return nil }
            return hub(for: connection)
        }
        connection.noHubBecause = { [weak self, weak connection] in
            guard let self, let connection else { return "" }
            return noHubBecause(for: connection.host)
        }
        // The discovery key changes when the Mac revokes another device: keep the latest.
        connection.hostChanged = { [weak self] in self?.save() ?? false }
        connection.caughtUpHook = { [weak self] in self?.shareSessions() }
        connection.needsYouChanged = { [weak self] in self?.shareSessions() }
        connection.stillWanted = { [weak self, weak connection] in
            guard let self, let connection else { return false }
            return wanted(connection)
        }
        connection.sharedNotSent = { [weak self] _, text in
            guard let self else { return }
            failedShares = SharedPaths.shares.entries.filter { $0.failure != nil }
            notice = text
        }
        connection.removedByHost = { [weak self, weak connection] in
            guard let self, let connection else { return }
            removedByHost(connection)
        }
        connection.outbox = outbox
        connection.outboxSettled = { [weak self] entry, result in
            guard let self else { return }
            settled(entry, result)
            Task { await self.refreshOutbox() }
        }
        return connection
    }

    @discardableResult
    private func save() -> Bool {
        store.save(hosts.map(\.host))
    }

    // MARK: The outbox, for the user

    /// The outbox as last read, off the main thread (`refreshOutbox`).
    private(set) var waitingEntries: [OutboxEntry] = []

    /// The commands for `host` that the Mac hasn't confirmed.
    func waiting(host: String) -> [OutboxEntry] { waitingEntries.filter { $0.host == host } }

    /// Reads the outbox again, off the main thread.
    func refreshOutbox() async {
        let outbox = outbox
        waitingEntries = await Task.detached(priority: .utility) { outbox.entries }.value
    }

    func discard(_ entry: OutboxEntry) async {
        let outbox = outbox
        await Task.detached(priority: .userInitiated) { _ = try? outbox.remove(entry.commandID) }.value
        await refreshOutbox()
    }

    /// Sends a stale command again, as of now.
    func sendAgain(_ entry: OutboxEntry) async {
        let outbox = outbox
        await Task.detached(priority: .userInitiated) { _ = try? outbox.renew(entry.commandID, nowMS: Date.now.unixMilliseconds) }.value
        host(entry.host)?.flushOutbox()
        await refreshOutbox()
    }

    /// The Mac answered a command from the outbox with a refusal, or with a message: the
    /// user is told. The entry is gone by then, so nothing offers to send it again.
    private func settled(_ entry: OutboxEntry, _ result: CommandResult) {
        if result.ok {
            guard let message = result.message else { return }
            notice = String(localized: "\(entry.userText): \(message.userText)", comment: "What was asked of the Mac, then what it said")
        } else {
            let why = HostConnection.CommandFailed(code: result.code, message: result.message).userText
            notice = String(localized: "Not done: \(entry.userText). \(why)") + Self.promptText(entry)
        }
    }

    /// A prompt's text, so a refused one needn't be written again.
    private static func promptText(_ entry: OutboxEntry) -> String {
        guard let object = try? JSONSerialization.jsonObject(with: entry.json) as? [String: Any],
              object["op"] as? String == "prompt.send", let text = object["text"] as? String
        else { return "" }
        return "\n" + text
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

/// A session to open.
struct OpenTarget: Equatable {
    var host: String
    var session: String
}
