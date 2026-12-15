import Foundation
import RCAKit
import UIKit

/// The app's state: this device's keys and the paired hosts with their connections.
@MainActor
@Observable
final class AppModel {
    private(set) var hosts: [HostConnection] = []
    /// Set when the keys can't be read (for example, before the first unlock).
    private(set) var keyError: String?
    /// A pairing link opened from outside the app (a URL or a pasted link).
    var pendingLink: String?
    /// A host to show, such as one just paired.
    var openHost: String?

    private var keys: DeviceKeys?
    private var active = false

    init() {
        loadKeys()
        if let keys {
            hosts = HostStore.standard.load().map { connection(for: $0, keys: keys) }
        }
    }

    private func loadKeys() {
        do {
            keys = try DeviceIdentity.load()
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

    func host(_ id: String) -> HostConnection? {
        hosts.first { $0.id == id }
    }

    // MARK: Foreground and background

    func becameActive() {
        active = true
        for h in hosts { h.start() }
    }

    func enteredBackground() {
        active = false
        for h in hosts { h.stop() }
    }

    // MARK: Pairing

    /// Adds (or replaces) a host after pairing, and connects to it.
    func add(_ paired: PairedHost) {
        guard let keys else { return }
        if let old = host(paired.id.text) {
            old.stop()
            hosts.removeAll { $0 === old }
        }
        let connection = connection(for: paired, keys: keys)
        hosts.append(connection)
        save()
        openHost = connection.id
        if active { connection.start() }
    }

    /// Forgets a host on this device. (The Mac keeps the device until `rca devices revoke`.)
    func remove(_ connection: HostConnection) {
        connection.stop()
        hosts.removeAll { $0 === connection }
        save()
    }

    private func connection(for host: PairedHost, keys: DeviceKeys) -> HostConnection {
        let connection = HostConnection(host: host, keys: keys)
        // The discovery key changes when the Mac revokes another device: keep the latest.
        connection.hostChanged = { [weak self] in self?.save() }
        return connection
    }

    private func save() {
        HostStore.standard.save(hosts.map(\.host))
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
