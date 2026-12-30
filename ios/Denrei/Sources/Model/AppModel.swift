import DenreiKit
import Foundation
import Network
import UIKit

/// The app's state: this device's keys and the paired hosts with their connections.
@MainActor
@Observable
final class AppModel: DeviceEvents {
    private(set) var hosts: [HostConnection] = []
    /// A pairing link opened from outside the app (a URL or a pasted link).
    var pendingLink: String?
    /// What was written in the pairing sheet when the lock closed it, for its next opening.
    @ObservationIgnored var pairingWritten: (link: String, name: String)?
    /// A host to show, such as one just paired.
    var openHost: String?
    /// A session to show, from the attention widget or a notification: its host's sessions open it once it is
    /// listed.
    var openSession: OpenTarget?
    /// What was shared to a session, waiting for a channel to its Mac.
    let outbox: Outbox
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
    /// What the user wants to be notified of.
    let notifications: Notifications

    private var keys: DeviceKeys?
    private var active = false
    private let store: HostStore
    /// The paired Macs as stored, and the device core, once the keys could be read.
    private var list: HostList?
    private var device: (any DeviceCalls)?
    /// Opens the device core: in tests, a stand-in for it.
    typealias Open = @MainActor (DeviceKeys, HostList, any DeviceEvents) -> (any DeviceCalls)?
    private let open: Open
    /// Looks for the Macs on the local network, while the app is active and one is to be found.
    private var discovery: Discovery?
    /// The pairings the core still has something to say of.
    private var pairings: [Int64: PairingAttempt] = [:]
    /// The Macs the core tells that this device unpaired itself.
    private var telling: Set<String> = []
    private let identity: @MainActor () throws -> DeviceKeys
    /// Watches the network while the app is active.
    private var monitor: NWPathMonitor?
    private var network: (satisfied: Bool, interfaces: [String])?
    /// The Mac whose screens are open: its sessions, or one of them, a launch. The app
    /// connects to a Mac only while it is wanted (`wanted(_:)`), not to every paired one.
    var shownHost: String? {
        didSet {
            guard let shownHost, shownHost != oldValue else { return }
            // Opening a Mac asks to connect to it: the app connects to it while in the
            // foreground, until the user closes the connection.
            keep(shownHost)
            want(shownHost)
        }
    }
    /// The Macs the user opened or connected to: connected while the app is in the
    /// foreground, until they close the connection.
    private(set) var kept: Set<String> = []
    /// Macs whose connection the user closed, until they open or connect to one again: not
    /// connected for being shown or the only Mac either (`wanted(_:)`).
    private(set) var closed: Set<String> = []

    init(
        store: HostStore = .standard, outbox: Outbox = Outbox(url: SharedPaths.outbox),
        unpairings: Unpairings = Unpairings(), notifications: Notifications = Notifications(),
        identity: @escaping @MainActor () throws -> DeviceKeys = DeviceIdentity.load,
        open: @escaping Open = { Device(keys: $0, hosts: $1, gateway: AppModel.gateway, events: $2) }
    ) {
        self.store = store
        self.outbox = outbox
        self.unpairings = unpairings
        self.identity = identity
        self.open = open
        self.notifications = notifications
        loadKeys()
        if keys == nil { store.excludeFromBackup() }
        notifications.model = self
        unpairings.changed = { [weak self] in self?.unpairingsChanged() }
    }

    /// The build's gateway (`DenreiGatewayURL`); `nil` without one: then the app reaches its Macs
    /// on the local network only.
    static var gateway: String? {
        let url = Bundle.main.object(forInfoDictionaryKey: "DenreiGatewayURL") as? String ?? ""
        return url.isEmpty ? nil : url
    }

    #if DEBUG
    /// Shows `hosts` in place of the paired ones, which stay as stored (Demo.swift).
    func demo(_ hosts: [HostConnection]) { self.hosts = hosts }

    /// Also which Macs the user connected to or closed, and the unpairings still to tell.
    func demo(kept: Set<String>, closed: Set<String>, unpairing: [PendingUnpairing]) {
        self.kept = kept
        self.closed = closed
        self.unpairing = unpairing
    }
    #endif

    /// Loads the keys, and with them the paired Macs and the device core.
    private func loadKeys() {
        let keys: DeviceKeys
        do { keys = try identity() } catch {
            Log.shared.add("cannot load the device keys: \(error)")
            return
        }
        self.keys = keys
        let list = HostList(store)
        self.list = list
        device = open(keys, list, self)
        hosts = list.all.map { connection(for: $0) }
        // A Mac both listed and to be told of its removal: the app ended as it was
        // forgotten, before the list was saved. It stays, as the list says.
        for host in hosts where unpairings.record(for: host.id) != nil { unpairings.remove(host.id) }
        tellUnpaired()
    }

    func deviceKeys() throws -> DeviceKeys {
        if keys == nil { loadKeys() }
        guard let keys else { throw ConnectionFailed.noKeys }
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

    // MARK: Foreground and background

    func becameActive() {
        active = true
        watchNetwork()
        // What the share extension left counts in which Macs are wanted.
        takeShares()
        for h in hosts where wanted(h) { h.start() }
        notifications.becameActive()
        tellUnpaired()
        unpairingsChanged()
        device?.call("foreground", ["on": true])
        lookAround()
        Task { await refreshOutbox() }
    }

    func enteredBackground() {
        active = false
        for host in hosts { host.drafts?.write() }
        // The extensions see the sessions as they were last.
        shareSessions()
        monitor?.cancel()
        monitor = nil
        network = nil
        device?.call("foreground", ["on": false])
        lookAround()
        // Each channel lets its transport go, kept to be resumed when the app comes back: in
        // the time iOS gives a suspending app.
        let closing = hosts.compactMap { $0.stop(sendOutbox: true, keep: true) }
        if !closing.isEmpty {
            let task = BackgroundTask(name: "denrei.close")
            Task {
                for c in closing { await c.value }
                task.end()
            }
        }
    }

    /// Tells the core of the interfaces in the order `NWPathMonitor` reports them (the one in use
    /// first), and when the network changes.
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
        guard active else { return }
        let before = network
        network = (satisfied, interfaces)
        guard satisfied else {
            if before?.satisfied == true { Log.shared.add("network: down") }
            return
        }
        // The first report is how the network is now; a repeat of the last one says nothing.
        let moved = before.map { $0.interfaces != interfaces } ?? false
        guard before == nil || before?.satisfied == false || moved else { return }
        if before != nil { Log.shared.add("network: up, \(interfaces.joined(separator: " "))") }
        device?.call("network", ["interfaces": interfaces, "no_local": cellularOnly, "moved": moved])
    }

    /// Looks for Macs on the local network only while there is one to find there: it takes power,
    /// and the first time it asks the user for access.
    private func lookAround() {
        let looks = active && device != nil
            && (hosts.contains(where: \.looksAround) || !pairings.isEmpty || !telling.isEmpty)
        guard looks else {
            discovery?.stop()
            device?.call("services_stopped")
            return
        }
        let discovery = discovery ?? Discovery { [weak self] around in
            self?.device?.call("services", [
                "services": around.services.map { CoreFields(["name": $0.name, "addrs": $0.addresses]).inJSON },
                "denied": around.denied,
            ])
        }
        self.discovery = discovery
        discovery.start()
    }

    // MARK: What the core says

    func stored(_ host: String) {
        guard let record = list?.host(host) else { return }
        self.host(host)?.stored(record)
        // A Mac's name or enrollment, or what makes one a hub, may be new.
        notifications.changed()
    }

    func heard(link: Int64, host: String, kind: String, json: Data) {
        defer { if kind != "msg" { lookAround() } }
        if kind.hasPrefix("pair.") || kind == "removed" || kind == "untold" {
            guard case .object(let said)? = try? JSONDecoder().decode(JSONValue.self, from: json) else { return }
            switch kind {
            case "removed": removed(host, from: said["enrollment"])
            case "untold": told(host, of: said["enrollment"], how: said["how"])
            default: paired(kind, said)
            }
        } else {
            self.host(host)?.heard(link: link, kind, json)
        }
    }

    /// The Mac removed this device, and said so with its key: on the channel, or in a reply through
    /// the relay. One about an earlier pairing changes nothing.
    private func removed(_ host: String, from enrollment: JSONValue?) {
        guard let connection = self.host(host), enrollment.number == connection.host.enrollment else { return }
        Log.shared.add("host \(host.prefix(6)): the Mac removed this device")
        removedByHost(connection)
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
        lookAround()
    }

    /// `id` is connected while the app is in the foreground, until the user closes the
    /// connection.
    private func keep(_ id: String) {
        closed.remove(id)
        kept.insert(id)
    }

    /// The user closed the connection to `id`: it isn't connected again until they open it
    /// or connect to it, or send it something.
    func closeConnection(_ id: String) {
        closed.insert(id)
        kept.remove(id)
        host(id)?.stop(sendOutbox: true)
        lookAround()
    }

    /// Connects to the Mac `id` when the app is in the foreground and it is wanted: it was
    /// opened, or something for it waits. It stays connected until the app goes to the
    /// background, and connects again when the app comes back if it is still wanted.
    func want(_ id: String) {
        guard active, let connection = host(id), wanted(connection) else { return }
        connection.start()
        lookAround()
    }

    // MARK: Pairing

    struct SaveFailed: LocalizedError {
        var errorDescription: String? { String(localized: "Couldn't save the paired Mac.") }
    }

    /// Starts pairing with the Mac of `link`, in place of any pairing under way. Throws for a link
    /// that can't be used.
    func pair(_ link: String, name: String) throws -> PairingAttempt {
        _ = try deviceKeys()
        let link = link.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let device, case .object(let checked)? = device.call("check_link", ["link": link]) else { throw ConnectionFailed.noKeys }
        guard case .string(let host)? = checked["host"] else { throw ConnectionFailed(checked["error"] ?? .null) }
        guard let number = device.call("pair", ["link": link, "name": name, "model": Self.model]).number else { throw ConnectionFailed.closed }
        let pairing = PairingAttempt(link: link, host: host, number: number, device: device)
        pairings[number] = pairing
        lookAround()
        return pairing
    }

    /// What the core says of a pairing.
    private func paired(_ kind: String, _ said: [String: JSONValue]) {
        guard let number = said["pairing"].number else { return }
        let pairing = pairings[number]
        let taken = pairing?.heard(kind, said) ?? false
        guard ["pair.done", "pair.failed", "pair.given_up"].contains(kind) else { return }
        pairings[number] = nil
        guard !taken else { return }
        if let host = said["host"].flatMap(PairedHost.init) {
            // The Mac confirmed as this device gave it up.
            unpairStray(host)
        } else if let pairing, pairing.givesLinkBack, said["spent"] == .bool(false), pendingLink == nil {
            pendingLink = pairing.link
        }
    }

    /// Adds (or replaces) a host after pairing, and connects to it. A host paired again
    /// keeps what its stored copy knows that is newer than the (possibly delayed) answer.
    /// Throws if it can't be stored: then nothing changes, and it isn't connected to.
    func add(_ paired: PairedHost) throws {
        guard let list, let device else { throw ConnectionFailed.noKeys }
        let id = paired.id.text
        guard list.adding(paired.id, { device.call("add", ["record": paired.inJSON]) }) != nil, let stored = list.host(id) else {
            Log.shared.add("cannot store the paired Mac \(id.prefix(6))")
            throw SaveFailed()
        }
        let old = host(id)
        // What the earlier pairing's link still says isn't about this one.
        let connection = connection(for: stored, earlierLinks: device.call("last_link").number ?? 0)
        hosts = hosts.filter { $0 !== old } + [connection]
        old?.left()
        // Not to be told it was unpaired: it holds this device again.
        telling.remove(id)
        unpairings.remove(id)
        notifications.changed()
        openHost = connection.id
        if active { connection.start() }
        lookAround()
    }

    /// A host the Mac paired that this device doesn't keep (the user cancelled as the Mac
    /// confirmed, or it couldn't be stored): unpaired again, so the Mac drops it too.
    func unpairStray(_ paired: PairedHost) {
        // Paired again and kept meanwhile: not this one's to undo.
        guard host(paired.id.text) == nil else { return }
        Log.shared.add("unpairing a Mac paired but not kept \(paired.id.text.prefix(6))")
        unpairings.tell(paired)
        telling.remove(paired.id.text)
        tellUnpaired()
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

    /// Opens a session of a paired host (from the attention widget, or a notification).
    func open(host: String, session: String) {
        guard self.host(host) != nil else { return }
        openSession = OpenTarget(host: host, session: session)
        openHost = host
    }

    /// Forgets a host (Forget): it goes from the list at once, and the Mac is told, so it
    /// drops this device too: on the channel if one is open, or else through the relay and
    /// on the local network until it acknowledges.
    func remove(_ connection: HostConnection) {
        guard let list, hosts.contains(where: { $0 === connection }) else { return }
        let failed = String(localized: "\(connection.hostName) wasn't forgotten: the list of Macs couldn't be saved. Try again.")
        // What the Mac is to be told is stored first: a host gone from the list with no record
        // left would stay paired on the Mac.
        // As the list has it: the core may have stored newer details just now.
        guard unpairings.tell(list.host(connection.id) ?? connection.host) else {
            unpairings.remove(connection.host.id.text)
            notice = failed
            return
        }
        // Kept after all if the list without it can't be saved: it would be back at the next
        // start, after the Mac dropped this device.
        guard list.forget(connection.host.id) else {
            unpairings.remove(connection.host.id.text)
            notice = failed
            return
        }
        telling.insert(connection.id)
        device?.call("remove", ["host": connection.id, "tell": true])
        drop(connection)
    }

    /// Has the core tell the Macs kept to be told (docs/spec/06-security.md#unpairing), but for those
    /// of no more use: past their time.
    private func tellUnpaired() {
        guard let device else { return }
        for record in unpairings.all {
            if record.expired(now: unixNow()) {
                Log.shared.add("unpairing: gave up on the Mac \(record.id.prefix(6)) (past its time)")
                stopTelling(record.id)
            } else if telling.insert(record.id).inserted {
                device.call("unpair", ["record": record.host.inJSON])
            }
        }
        lookAround()
    }

    /// The core need not tell the Mac any more: it took the unpairing, no longer holds this device,
    /// or can't be reached in any way.
    private func told(_ host: String, of enrollment: JSONValue?, how: JSONValue?) {
        guard telling.contains(host) else { return }
        unpairings.settled(host, enrollment: enrollment.number)
        if unpairings.record(for: host) == nil { telling.remove(host) }
    }

    private func stopTelling(_ id: String) {
        unpairings.remove(id)
        telling.remove(id)
        device?.call("stop_unpairing", ["host": id])
    }

    /// The user stops trying to tell a Mac this device unpaired itself from: what was kept
    /// for it goes (its keys and address, what finds it), and the list says how to remove
    /// this device at the Mac.
    func stopUnpairing(_ id: String) {
        guard let record = unpairings.record(for: id) else { return }
        stopTelling(id)
        lookAround()
        Log.shared.add("unpairing: stopped telling the Mac \(id.prefix(6))")
        notice = String(localized: "\(record.host.name) wasn't told. To remove this device there too, choose Paired Devices… in the Denrei menu on the Mac, and revoke it.")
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
        let saved = list?.forget(connection.host.id) ?? false
        device?.call("remove", ["host": connection.id, "tell": false])
        drop(connection)
        notice = text
        return saved
    }

    /// Drops a host that the list and the core no longer have.
    private func drop(_ connection: HostConnection) {
        connection.left()
        hosts.removeAll { $0 === connection }
        notifications.changed()
        notifications.forgot(host: connection.id)
        Task { [id = connection.host.id] in await ImageCache.shared.forget(host: id) }
        // What it held for a launch goes with it.
        connection.launching.forget()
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
        // The one left is the only Mac.
        for h in hosts { want(h.id) }
        lookAround()
    }

    private func connection(for host: PairedHost, earlierLinks: Int64 = 0) -> HostConnection {
        let connection = HostConnection(host: host, device: device, earlierLinks: earlierLinks, drafts: KeptDrafts(host: host.id))
        connection.caughtUpHook = { [weak self, weak connection] fresh in
            guard let self, let connection else { return }
            shareSessions()
            notifications.connected(to: connection, fresh: fresh)
        }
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
        connection.outbox = outbox
        connection.outboxSettled = { [weak self] entry, result in
            guard let self else { return }
            settled(entry, result)
            Task { await self.refreshOutbox() }
        }
        return connection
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
            let why = HostConnection.CommandFailed(code: result.code, message: result.message).words().text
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

extension Optional where Wrapped == JSONValue {
    /// A whole number, if it is one.
    fileprivate var number: Int64? { if case .integer(let n)? = self { n } else { nil } }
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
