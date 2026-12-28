import DenreiKit
import Foundation
import Synchronization

/// The paired Macs as they are stored. The device core keeps them up to date from its threads
/// (`keep`), and the app adds and forgets.
nonisolated final class HostList: Sendable {
    private struct Lists {
        var hosts: [PairedHost]
        /// The Macs being added: any other the core keeps is one of the list, or is gone from it.
        var adding: Set<KeyID> = []
    }

    private let store: HostStore
    private let lists: Mutex<Lists>

    init(_ store: HostStore) {
        self.store = store
        lists = Mutex(Lists(hosts: store.load()))
    }

    var all: [PairedHost] { lists.withLock { $0.hosts } }

    func host(_ id: String) -> PairedHost? { all.first { $0.id.text == id } }

    /// Stores what the core has of a Mac. False if it couldn't be: the list then has it as before.
    /// One forgotten meanwhile stays out of the list.
    func keep(_ record: PairedHost) -> Bool {
        lists.withLock { lists in
            var hosts = lists.hosts
            if lists.adding.contains(record.id) {
                // One paired again is the latest.
                hosts.removeAll { $0.id == record.id }
                hosts.append(record)
            } else if let i = hosts.firstIndex(where: { $0.id == record.id }) {
                hosts[i] = record
            } else {
                return true
            }
            guard store.save(hosts) else { return false }
            lists.hosts = hosts
            return true
        }
    }

    /// The core stores `id`, a Mac just paired, in `add`.
    func adding<R>(_ id: KeyID, _ add: () throws -> R) rethrows -> R {
        lists.withLock { _ = $0.adding.insert(id) }
        defer { lists.withLock { _ = $0.adding.remove(id) } }
        return try add()
    }

    /// Takes a Mac off the list. False if the list without it couldn't be stored: it stays then.
    func forget(_ id: KeyID) -> Bool {
        lists.withLock { lists in
            let hosts = lists.hosts.filter { $0.id != id }
            guard store.save(hosts) else { return false }
            lists.hosts = hosts
            return true
        }
    }
}
