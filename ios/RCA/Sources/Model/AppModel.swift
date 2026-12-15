import CryptoKit
import Foundation
import Network
import RCAKit
import UIKit

/// The app's state: this device's keys and the paired hosts with their connections.
@MainActor
@Observable
final class AppModel: PushHosts {
    private(set) var hosts: [HostConnection] = []
    /// Set when the keys can't be read (for example, before the first unlock).
    private(set) var keyError: String?
    /// A pairing link opened from outside the app (a URL or a pasted link).
    var pendingLink: String?
    /// A host to show, such as one just paired.
    var openHost: String?
    /// APNs, the gateway binding and the push addresses.
    let push: PushService
    /// The internet path, when the build has a gateway: offers go out through it.
    let internet: InternetPath?

    private var keys: DeviceKeys?
    private var active = false
    private let store: HostStore
    private let identity: @MainActor () throws -> DeviceKeys
    /// Watches the network while the app is active.
    private var monitor: NWPathMonitor?
    private var network: (satisfied: Bool, interfaces: [String])?

    init(
        push: PushService = PushService(), store: HostStore = .standard,
        identity: @escaping @MainActor () throws -> DeviceKeys = DeviceIdentity.load
    ) {
        self.push = push
        self.store = store
        self.identity = identity
        internet = push.offers.map { InternetPath(post: $0) }
        loadKeys()
        if let keys {
            hosts = store.load().map { connection(for: $0, keys: keys) }
        } else {
            store.excludeFromBackup()
        }
        push.model = self
    }

    private func loadKeys() {
        do {
            keys = try identity()
            keyError = nil
        } catch {
            keyError = String(describing: error)
            Log.shared.add("cannot load the device keys: \(error)")
        }
    }

    func deviceKeys() throws -> DeviceKeys {
        if keys == nil { loadKeys() }
        guard let keys else { throw ConnectionError.unexpected(keyError ?? "no device keys") }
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
        watchNetwork()
        for h in hosts { h.start() }
        push.becameActive()
    }

    func enteredBackground() {
        active = false
        monitor?.cancel()
        monitor = nil
        network = nil
        for h in hosts { h.stop() }
        push.enteredBackground()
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
        monitor.start(queue: DispatchQueue(label: "rca.network"))
        self.monitor = monitor
    }

    private func networkChanged(satisfied: Bool, interfaces: [String]) {
        guard active else { return }
        let before = network
        network = (satisfied, interfaces)
        internet?.setInterfaces(interfaces)
        // The first report is how the network is now; so is a repeat of the last one.
        guard let before, before.satisfied != satisfied || before.interfaces != interfaces else { return }
        Log.shared.add("network: \(satisfied ? "up" : "down"), \(interfaces.joined(separator: " "))")
        guard satisfied else { return }
        for h in hosts { h.networkChanged(interfaces: before.interfaces != interfaces) }
    }

    // MARK: Pairing

    struct SaveFailed: Error, CustomStringConvertible {
        var description: String { String(localized: "Couldn't save the paired Mac.") }
    }

    /// Adds (or replaces) a host after pairing, and connects to it. A host paired again
    /// keeps what its stored copy knows that is newer than the (possibly delayed) answer.
    /// Throws if it can't be stored: then nothing changes, and it isn't connected to (its
    /// first channel would acknowledge an address this device hasn't kept).
    func add(_ paired: PairedHost) throws {
        guard let keys else { throw ConnectionError.unexpected(keyError ?? "no device keys") }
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
        openHost = connection.id
        if active { connection.start() }
        // The address sent with the pairing request is acknowledged over the first channel,
        // or else given again.
        push.tick()
    }

    /// Forgets a host on this device. (The Mac keeps the device until `rca devices revoke`.)
    func remove(_ connection: HostConnection) {
        connection.stop()
        hosts.removeAll { $0 === connection }
        save()
        push.forget(host: connection.host.id)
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
        connection.addressesAcked = { [weak self, weak connection] acks in
            guard let self, let connection else { return }
            push.acknowledged(host: connection.host.id, acks)
        }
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
