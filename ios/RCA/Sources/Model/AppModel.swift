import CryptoKit
import Foundation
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

    private var keys: DeviceKeys?
    private var active = false

    init(push: PushService = PushService()) {
        self.push = push
        loadKeys()
        if let keys {
            hosts = HostStore.standard.load().map { connection(for: $0, keys: keys) }
        } else {
            HostStore.standard.excludeFromBackup()
        }
        push.model = self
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

    func boxKey() throws -> P256.KeyAgreement.PrivateKey? {
        try DeviceIdentity.boxKey()
    }

    func host(_ id: String) -> HostConnection? {
        hosts.first { $0.id == id }
    }

    // MARK: Foreground and background

    func becameActive() {
        active = true
        for h in hosts { h.start() }
        push.becameActive()
    }

    func enteredBackground() {
        active = false
        for h in hosts { h.stop() }
        push.enteredBackground()
    }

    // MARK: Pairing

    /// Adds (or replaces) a host after pairing, and connects to it. A host paired again
    /// keeps what its stored copy knows that is newer than the (possibly delayed) answer.
    func add(_ paired: PairedHost) {
        guard let keys else { return }
        var paired = paired
        if let old = host(paired.id.text) {
            paired = old.host.pairedAgain(as: paired)
            old.stop()
            hosts.removeAll { $0 === old }
        }
        let connection = connection(for: paired, keys: keys)
        hosts.append(connection)
        save()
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
