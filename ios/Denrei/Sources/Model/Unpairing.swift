import CryptoKit
import DenreiKit
import Foundation

/// A Mac this device unpaired itself from (Forget, or a pairing it didn't keep), kept until
/// the Mac takes its `unpaired` (docs/spec/06-security.md#unpairing): through the relay, or on
/// a channel opened for it on the local network (`UnpairDelivery`). Kept in the Keychain: it
/// holds what reaches the Mac (its grant for this device, its discovery key and last
/// address), and only this device needs them.
struct Unpairing: Codable {
    /// How long this device keeps telling a Mac it unpaired itself from: as long as a Mac
    /// that is away (a laptop on a trip) can be expected back.
    static let lifetime: UInt64 = 30 * 86_400

    /// The Mac as it was paired: its keys, the enrollment, its grant, its discovery key and
    /// last address.
    private(set) var host: PairedHost
    /// The tries through the relay so far, and when the next is due (Unix seconds).
    private(set) var attempts = 0
    private(set) var next: UInt64 = 0
    /// When it is given up (Unix seconds).
    private(set) var expires: UInt64

    init(host: PairedHost, now: UInt64 = unixNow()) {
        self.host = host
        expires = now + Self.lifetime
    }

    private enum CodingKeys: String, CodingKey {
        case kind, host, attempts, next, expires
    }

    /// Only a record of this device telling the Mac reads: any other kind is of no more use.
    init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        guard try c.decodeIfPresent(String.self, forKey: .kind) ?? "telling" == "telling" else {
            throw DecodingError.dataCorruptedError(forKey: .kind, in: c, debugDescription: "not telling")
        }
        host = try c.decode(PairedHost.self, forKey: .host)
        attempts = try c.decodeIfPresent(Int.self, forKey: .attempts) ?? 0
        next = try c.decodeIfPresent(UInt64.self, forKey: .next) ?? 0
        // One without an end is past it.
        expires = try c.decodeIfPresent(UInt64.self, forKey: .expires) ?? 0
    }

    func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode("telling", forKey: .kind)
        try c.encode(host, forKey: .host)
        try c.encode(attempts, forKey: .attempts)
        try c.encode(next, forKey: .next)
        try c.encode(expires, forKey: .expires)
    }

    var id: String { host.id.text }

    /// Whether the Mac can be told through the relay: its grant for this device is good.
    func reachable(device: P256.Signing.PublicKey, now: UInt64) -> Bool {
        host.usableGrant(device: device, now: now) != nil
    }

    /// Whether the Mac can be looked for on the local network to be told: with its discovery
    /// key or last address.
    func findable() -> Bool {
        host.discoveryKey != nil || host.lastAddress != nil
    }

    func expired(now: UInt64) -> Bool { now >= expires }

    /// Whether the record is still of use: not past its time, with the enrollment to name
    /// (`UnpairChannel`, `UnpairRelay`), and a way to reach the Mac.
    func kept(device: P256.Signing.PublicKey, now: UInt64) -> Bool {
        !expired(now: now) && host.enrollment != nil && (reachable(device: device, now: now) || findable())
    }

    /// Whether a try through the relay is due.
    func due(now: UInt64) -> Bool { now >= next }

    /// The wait after relay try number `attempts` (from 0): from a minute, doubling up to 6
    /// hours, or what the gateway asked for if longer.
    mutating func tried(now: UInt64, retryAfter: UInt64? = nil) {
        next = now + max(min(6 * 3600, 60 << UInt64(min(attempts, 9))), retryAfter ?? 0)
        attempts += 1
    }
}

/// The unpairings, as one Keychain item. The Keychain may refuse before the first unlock: a
/// record made meanwhile is kept in memory and joins the stored ones once they can be read.
@MainActor
final class Unpairings {
    static let account = "unpairings"

    private let secrets: any SecretStore
    /// Called after each change, kept or waiting (the list of Macs being told shows them).
    var changed: (() -> Void)?
    /// `nil` until read.
    private var stored: [Unpairing]?
    /// Changes made while the item couldn't be read, by host id (`nil`: removed).
    private var waiting: [String: Unpairing?] = [:]
    /// The item holds entries that didn't decode, to leave it when it is written next.
    private var rewrite = false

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

    /// The Mac took this device's `unpaired` for `enrollment`, or no longer holds it: nothing
    /// more to tell it, unless a later pairing replaced the record meanwhile.
    func settled(_ id: String, enrollment: Int64?) {
        guard let record = record(for: id), record.host.enrollment == enrollment else { return }
        remove(id)
    }

    /// Keeps telling the Mac `host` this device unpaired itself, unless a record for this
    /// pairing or a later one is kept already. False if the record couldn't be stored (it is
    /// still kept for now).
    @discardableResult
    func tell(_ host: PairedHost) -> Bool {
        if let kept = record(for: host.id.text), let later = kept.host.enrollment, let this = host.enrollment,
           later >= this
        {
            return true
        }
        return put(Unpairing(host: host))
    }

    private func change(_ id: String, to record: Unpairing?) -> Bool {
        defer { changed?() }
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
        rewrite = false
        waiting[id] = nil
        return true
    }

    /// Reads the item once, and stores what changed meanwhile (again each time, until it
    /// is stored).
    private func read() {
        if stored == nil {
            do {
                let data = try secrets.read(Self.account)
                let entries = try data.map { try JSONDecoder().decode([Stored].self, from: $0) } ?? []
                let records = entries.compactMap(\.record)
                stored = records
                // Those of no more use (another kind, from an earlier version) leave the item,
                // at a later read if not now.
                rewrite = records.count < entries.count
            } catch {
                Log.shared.add("cannot read the Macs to unpair from: \(error)")
                return
            }
        }
        if rewrite, waiting.isEmpty, let records = stored, write(records) { rewrite = false }
        guard !waiting.isEmpty, var records = stored else { return }
        for (id, change) in waiting {
            records.removeAll { $0.id == id }
            if let change { records.append(change) }
        }
        if write(records) {
            stored = records
            rewrite = false
            waiting = [:]
        }
    }

    private func write(_ records: [Unpairing]) -> Bool {
        do {
            if records.isEmpty {
                guard secrets.delete(Self.account) else {
                    Log.shared.add("cannot clear the Macs to unpair from")
                    return false
                }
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

/// One stored record, or none for one that doesn't read.
private struct Stored: Decodable {
    let record: Unpairing?

    init(from decoder: any Decoder) throws {
        record = try? Unpairing(from: decoder)
    }
}
