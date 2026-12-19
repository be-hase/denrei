import CryptoKit
import DenreiKit
import Foundation

/// A Mac this device is no longer paired with, kept until both ends have dropped the
/// pairing (docs/spec/06-security.md#unpairing). Kept in the Keychain: it holds the Mac app's
/// address for this device, and only this device needs it.
struct Unpairing: Codable {
    enum Kind: String, Codable {
        /// This device unpaired itself (Forget, or a pairing it didn't keep): its `unpaired`
        /// goes to the Mac, with backoff, until the Mac's `unpaired.ack`.
        case telling
        /// The Mac removed this device: a repeat of its `unpaired` is acknowledged again.
        case told
    }

    var kind: Kind
    /// The Mac as it was paired: its keys, the enrollment, and the Mac app's address for
    /// this device. Nothing that finds it on the network.
    private(set) var host: PairedHost
    /// This device's address for the Mac, where its `unpaired.ack` goes.
    var reply: Signed?
    /// The tries so far, and when the next is due (Unix seconds).
    var attempts = 0
    var next: UInt64 = 0

    init(kind: Kind, host: PairedHost, reply: Signed?) {
        self.kind = kind
        var host = host
        host.restore(discoveryKey: nil, epoch: 0)
        host.lastAddress = nil
        self.host = host
        self.reply = reply
    }

    var id: String { host.id.text }

    /// Whether the Mac can still be reached by push: past that it can't be told, nor
    /// answered, and the record goes.
    func reachable(device: P256.Signing.PublicKey, now: UInt64) -> Bool {
        host.usableHostPush(device: device, now: now) != nil
    }

    /// The gateway refused the Mac app's address for good.
    mutating func gone(sig: String) {
        _ = host.hostPushGone(sig: sig)
    }

    /// Whether a message names this record's enrollment. One held without an enrollment
    /// (a Mac stored before it was kept) matches none: an old message can't be told from a
    /// current one.
    func names(_ enrollment: Int64) -> Bool {
        host.enrollment == enrollment
    }

    var schedule: PushSchedule {
        get { PushSchedule(attempts: attempts, next: next) }
        set { (attempts, next) = (newValue.attempts, newValue.next) }
    }
}

/// The unpairings, as one Keychain item. The Keychain may refuse before the first unlock: a
/// record made meanwhile is kept in memory and joins the stored ones once they can be read.
@MainActor
final class Unpairings {
    static let account = "unpairings"

    private let secrets: any SecretStore
    /// `nil` until read.
    private var stored: [Unpairing]?
    /// Changes made while the item couldn't be read, by host id (`nil`: removed).
    private var waiting: [String: Unpairing?] = [:]

    init(secrets: any SecretStore = KeychainStore()) {
        self.secrets = secrets
    }

    /// All of them, by host id.
    var all: [Unpairing] {
        read()
        var records = Dictionary((stored ?? []).map { ($0.id, $0) }, uniquingKeysWith: { _, new in new })
        for (id, change) in waiting { records[id] = change }
        return records.values.sorted { $0.id < $1.id }
    }

    func record(for id: String) -> Unpairing? {
        all.first { $0.id == id }
    }

    /// Keeps `record` in place of any for the same host. False if it couldn't be stored (it
    /// is still kept for now).
    @discardableResult
    func put(_ record: Unpairing) -> Bool {
        change(record.id, to: record)
    }

    @discardableResult
    func remove(_ id: String) -> Bool {
        change(id, to: nil)
    }

    private func change(_ id: String, to record: Unpairing?) -> Bool {
        read()
        guard var records = stored, waiting.isEmpty else {
            waiting[id] = .some(record)
            return false
        }
        records.removeAll { $0.id == id }
        if let record { records.append(record) }
        guard write(records) else {
            waiting[id] = .some(record)
            return false
        }
        stored = records
        waiting[id] = nil
        return true
    }

    /// Reads the item once, and stores what changed meanwhile (again each time, until it
    /// is stored).
    private func read() {
        if stored == nil {
            do {
                let data = try secrets.read(Self.account)
                stored = try data.map { try JSONDecoder().decode([Unpairing].self, from: $0) } ?? []
            } catch {
                Log.shared.add("cannot read the Macs to unpair from: \(error)")
                return
            }
        }
        guard !waiting.isEmpty, var records = stored else { return }
        for (id, change) in waiting {
            records.removeAll { $0.id == id }
            if let change { records.append(change) }
        }
        if write(records) {
            stored = records
            waiting = [:]
        }
    }

    private func write(_ records: [Unpairing]) -> Bool {
        do {
            if records.isEmpty {
                secrets.delete(Self.account)
            } else {
                try secrets.write(Self.account, JSONEncoder().encode(records))
            }
            return true
        } catch {
            Log.shared.add("cannot keep the Macs to unpair from: \(error)")
            return false
        }
    }
}
