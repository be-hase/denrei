import DenreiKit
import Foundation

/// Where secrets are kept: the Keychain in the app.
nonisolated protocol SecretStore: Sendable {
    func read(_ account: String) throws -> Data?
    /// Replaces the item in place (never deleting it first).
    func write(_ account: String, _ data: Data) throws
    /// False if the item couldn't be deleted.
    @discardableResult
    func delete(_ account: String) -> Bool
}

nonisolated struct KeychainStore: SecretStore {
    func read(_ account: String) throws -> Data? { try Keychain.read(account) }
    func write(_ account: String, _ data: Data) throws { try Keychain.write(account, data) }
    func delete(_ account: String) -> Bool { Keychain.delete(account) }
}

/// The paired hosts. The file in Application Support holds what isn't sensitive (ids,
/// public keys, names). What finds and reaches a host, its discovery key, last address, own
/// addresses and its grant for this device on the relay, stays in a Keychain item per host that never
/// leaves this device: not synced, and not restored onto another device from a backup. Both
/// are readable after the first unlock, so the app can use them in the background. The file
/// is in the App Group container.
///
/// The file holds a host's locator only when it couldn't be written to the Keychain (or
/// from before locators moved there). Each copy carries a revision, raised whenever the
/// locator changes, and the higher one wins: which copy is newer never depends on where it
/// is, since a save can fail halfway (the Keychain written, the file not).
nonisolated struct HostStore: Sendable {
    /// In the App Group container. A file in Application Support moves there; if it can't, it
    /// stays in use where it is, and the move is tried again at the next launch.
    static let standard: HostStore = {
        let url = SharedPaths.hosts
        let old = URL.applicationSupportDirectory.appending(path: "hosts.json")
        let files = FileManager.default
        if url != old, !files.fileExists(atPath: url.path(percentEncoded: false)),
           files.fileExists(atPath: old.path(percentEncoded: false))
        {
            do {
                try files.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
                try files.moveItem(at: old, to: url)
            } catch {
                Log.add("cannot move the hosts to the App Group: \(error)")
                return HostStore(url: old, secrets: KeychainStore())
            }
        }
        return HostStore(url: url, secrets: KeychainStore())
    }()

    let url: URL
    let secrets: any SecretStore

    private static func account(_ id: KeyID) -> String { "host.\(id.text).locator" }

    /// What finds and reaches a host: its discovery key (with its epoch), last address and own
    /// addresses, and its grant for this device on the relay. With its revision.
    private struct Locator: Codable {
        var discoveryKey: Data?
        /// 0 for a copy from before epochs were kept.
        var discoveryEpoch: UInt64
        var lastAddress: String?
        /// Empty for a copy from before addresses were kept.
        var addresses: [String]
        var grant: Signed?
        /// Raised with every change. Copies from before revisions count as 0.
        var revision: UInt64

        enum CodingKeys: String, CodingKey {
            case discoveryKey = "discovery_key"
            case discoveryEpoch = "discovery_epoch"
            case lastAddress = "last_address"
            case addresses
            case grant
            case revision
        }

        init(_ host: PairedHost, revision: UInt64 = 0) {
            discoveryKey = host.discoveryKey
            discoveryEpoch = host.discoveryEpoch
            lastAddress = host.lastAddress
            addresses = host.addresses
            grant = host.grant
            self.revision = revision
        }

        init(from decoder: any Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            discoveryKey = try c.decodeIfPresent(Data.self, forKey: .discoveryKey)
            discoveryEpoch = try c.decodeIfPresent(UInt64.self, forKey: .discoveryEpoch) ?? 0
            lastAddress = try c.decodeIfPresent(String.self, forKey: .lastAddress)
            addresses = (try? c.decodeIfPresent([String].self, forKey: .addresses)) ?? []
            grant = try? c.decodeIfPresent(Signed.self, forKey: .grant)
            revision = try c.decodeIfPresent(UInt64.self, forKey: .revision) ?? 0
        }

        func encode(to encoder: any Encoder) throws {
            var c = encoder.container(keyedBy: CodingKeys.self)
            try c.encodeIfPresent(discoveryKey, forKey: .discoveryKey)
            if discoveryKey != nil { try c.encode(discoveryEpoch, forKey: .discoveryEpoch) }
            try c.encodeIfPresent(lastAddress, forKey: .lastAddress)
            if !addresses.isEmpty { try c.encode(addresses, forKey: .addresses) }
            try c.encodeIfPresent(grant, forKey: .grant)
            try c.encode(revision, forKey: .revision)
        }

        var isEmpty: Bool { discoveryKey == nil && lastAddress == nil && addresses.isEmpty && grant == nil }

        func sameAs(_ other: Locator) -> Bool {
            discoveryKey == other.discoveryKey && discoveryEpoch == other.discoveryEpoch
                && lastAddress == other.lastAddress && addresses == other.addresses && grant == other.grant
        }

        func apply(to host: inout PairedHost) {
            host.restore(discoveryKey: discoveryKey, epoch: discoveryEpoch)
            host.lastAddress = lastAddress
            host.addresses = addresses
            host.restore(grant: grant)
        }

        static func strip(_ host: inout PairedHost) {
            Locator(discoveryKey: nil, discoveryEpoch: 0, lastAddress: nil, addresses: [], grant: nil, revision: 0)
                .apply(to: &host)
        }

        init(
            discoveryKey: Data?, discoveryEpoch: UInt64, lastAddress: String?, addresses: [String], grant: Signed?,
            revision: UInt64
        ) {
            self.discoveryKey = discoveryKey
            self.discoveryEpoch = discoveryEpoch
            self.lastAddress = lastAddress
            self.addresses = addresses
            self.grant = grant
            self.revision = revision
        }

        /// The newer of two copies. On a tie the file's wins: only copies from before
        /// revisions tie, and then the file held one only when the Keychain had refused it.
        static func newest(file: Locator?, keychain: Locator?) -> Locator? {
            guard let file else { return keychain }
            guard let keychain else { return file }
            return file.revision >= keychain.revision ? file : keychain
        }
    }

    /// One host in the file: the host (with its locator only if the Keychain refused it), and
    /// that locator's revision.
    private struct Entry: Codable {
        /// `nil` if it can't be decoded.
        var host: PairedHost?
        var revision: UInt64?

        private enum Key: String, CodingKey { case revision = "locator_revision" }

        init(host: PairedHost, revision: UInt64?) {
            self.host = host
            self.revision = revision
        }

        init(from decoder: any Decoder) throws {
            host = try? PairedHost(from: decoder)
            revision = try? decoder.container(keyedBy: Key.self).decodeIfPresent(UInt64.self, forKey: .revision)
        }

        func encode(to encoder: any Encoder) throws {
            try host?.encode(to: encoder)
            var c = encoder.container(keyedBy: Key.self)
            try c.encodeIfPresent(revision, forKey: .revision)
        }

        /// The locator in the file, if any.
        var locator: Locator? {
            guard let host else { return nil }
            let locator = Locator(host, revision: revision ?? 0)
            return locator.isEmpty ? nil : locator
        }
    }

    private func readEntries() -> [Entry]? {
        guard let data = try? Data(contentsOf: url) else { return nil }
        return try? JSONDecoder().decode([Entry].self, from: data)
    }

    /// The Keychain's copy of a host's locator. Throws if it can't be read.
    private func keychainLocator(_ id: KeyID) throws -> Locator? {
        try secrets.read(Self.account(id)).map { try JSONDecoder().decode(Locator.self, from: $0) }
    }

    /// Takes a file from a version that didn't exclude it out of the backups. Also called
    /// when the hosts can't be loaded (the device keys can't be read yet).
    func excludeFromBackup() {
        guard FileManager.default.fileExists(atPath: url.path(percentEncoded: false)) else { return }
        url.excludeFromBackup()
    }

    /// The stored hosts. An entry that can't be read is skipped (and logged), not fatal:
    /// the user pairs that Mac again. Of a locator's two copies the newer is used; one found
    /// in the file is moved to the Keychain, and leaves the file once that write succeeded.
    func load() -> [PairedHost] {
        guard FileManager.default.fileExists(atPath: url.path(percentEncoded: false)) else { return [] }
        excludeFromBackup()
        guard let entries = readEntries() else {
            Log.add("cannot read the stored hosts; pair again")
            return []
        }
        var hosts: [PairedHost] = []
        var inFile = false
        for entry in entries {
            guard var host = entry.host else { continue }
            let fromFile = entry.locator
            if fromFile != nil { inFile = true }
            var fromKeychain: Locator?
            do {
                fromKeychain = try keychainLocator(host.id)
            } catch {
                Log.add("cannot read how to find host \(host.id.text.prefix(6)): \(error)")
            }
            let newest = Locator.newest(file: fromFile, keychain: fromKeychain)
            if let newest { newest.apply(to: &host) } else { Locator.strip(&host) }
            hosts.append(host)
        }
        if hosts.count < entries.count {
            Log.add("skipped \(entries.count - hosts.count) stored host(s) that can't be read; pair again")
        }
        if inFile { save(hosts) }
        return hosts
    }

    /// Saves `hosts`. A locator that differs from the newest stored copy gets the next
    /// revision. Each is updated in place in the Keychain (never deleted and added again),
    /// and the file is written only once those are stored, so at every moment one copy of
    /// each exists. A locator the Keychain refuses stays in the file, with its revision. A
    /// host without one (its item couldn't be read) keeps the item it has. Items of hosts no
    /// longer listed go after the file. True only if the file (the list of hosts) was
    /// written and each locator is stored, in the Keychain or in that file: a host whose
    /// locator reached only the Keychain isn't stored if the file doesn't list it. If the file
    /// can't be written, the items written go back to what they held (best effort).
    @discardableResult
    func save(_ hosts: [PairedHost]) -> Bool {
        let before = readEntries() ?? []
        var inFile: [KeyID: Locator] = [:]
        for entry in before {
            if let id = entry.host?.id, let locator = entry.locator { inFile[id] = locator }
        }
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys  // the same locator encodes the same: not rewritten
        // The items written here, with what they held before (`nil`: none), to put back if the
        // file can't be written.
        var written: [(account: String, before: Data?)] = []
        let file = hosts.map { host -> Entry in
            var stripped = host
            var locator = Locator(host)
            guard !locator.isEmpty else { return Entry(host: stripped, revision: nil) }
            let newest = Locator.newest(file: inFile[host.id], keychain: try? keychainLocator(host.id))
            locator.revision = newest.map { $0.sameAs(locator) ? $0.revision : $0.revision + 1 } ?? 1
            let account = Self.account(host.id)
            do {
                // One that can't be read can't be put back: it is written all the same.
                let before = Result { try secrets.read(account) }
                try secrets.write(account, encoder.encode(locator))
                if case .success(let before) = before { written.append((account, before)) }
                Locator.strip(&stripped)
                return Entry(host: stripped, revision: nil)
            } catch {
                // Kept in the file rather than lost; moved again at the next start.
                Log.add("cannot keep how to find host \(host.id.text.prefix(6)) in the Keychain: \(error)")
                return Entry(host: stripped, revision: locator.revision)
            }
        }
        do {
            try FileManager.default.createDirectory(
                at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try JSONEncoder().encode(file).write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
            // What it may hold (a discovery key, a grant) belongs to this device only.
            url.excludeFromBackup()
        } catch {
            Log.add("cannot save the hosts: \(error)")
            // Not saved: the items go back to what they held, so the next start doesn't pick
            // up what this save was for (best effort).
            for (account, before) in written {
                if let before {
                    do { try secrets.write(account, before) } catch {
                        Log.add("cannot put back how to find a host: \(error)")
                    }
                } else {
                    secrets.delete(account)
                }
            }
            return false
        }
        let kept = Set(hosts.map(\.id))
        for gone in before.compactMap(\.host?.id) where !kept.contains(gone) {
            secrets.delete(Self.account(gone))
        }
        return true
    }
}

/// A small in-memory log of events and ids, without content, for Settings > Debug log.
@MainActor
@Observable
final class Log {
    static let shared = Log()
    private(set) var lines: [String] = []

    func add(_ line: String) {
        let stamp = Date.now.formatted(date: .omitted, time: .standard)
        lines.append("\(stamp) \(line)")
        if lines.count > 500 { lines.removeFirst(lines.count - 500) }
    }

    /// From any thread.
    nonisolated static func add(_ line: String) {
        if Thread.isMainThread {
            MainActor.assumeIsolated { shared.add(line) }
        } else {
            DispatchQueue.main.async { MainActor.assumeIsolated { shared.add(line) } }
        }
    }
}

nonisolated extension URL {
    /// Keeps the file out of backups: it holds host locators, which belong to this device
    /// only.
    func excludeFromBackup() {
        var url = self
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? url.setResourceValues(values)
    }
}
