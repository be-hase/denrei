import CryptoKit
import Foundation
import Security

// What the app shares with its extensions (docs/spec/07-ios-app.md#targets): files in the App
// Group container, and the device keys in a keychain access group.

/// The App Group container, named by the bundle's `DenreiAppGroup`.
public enum AppGroup {
    /// The group of the app and its notification extensions (the hosts, the device outbox,
    /// the replay guard, the verified alerts), from the bundle's Info.plist.
    public static var identifier: String? { info("DenreiAppGroup") }
    /// The group of the app and its widgets only: what the attention widget shows.
    public static var widgetIdentifier: String? { info("DenreiWidgetGroup") }
    /// The group of the app and its share extension only: where to share to, and what was
    /// shared.
    public static var shareIdentifier: String? { info("DenreiShareGroup") }

    private static func info(_ key: String) -> String? {
        (Bundle.main.object(forInfoDictionaryKey: key) as? String).flatMap { $0.isEmpty ? nil : $0 }
    }

    /// The group's container, or `nil` when the build has none (no entitlement, such as an
    /// unsigned build): then nothing is shared with the extensions.
    public static var container: URL? { container(identifier) }

    private static func container(_ id: String?) -> URL? {
        id.flatMap { FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: $0) }
    }

    /// Where shared files go: in the container, or this process's Application Support when
    /// there is none.
    public static var directory: URL {
        (container ?? URL.applicationSupportDirectory).appending(path: "denrei", directoryHint: .isDirectory)
    }

    /// The widgets' files: in their own group, which the other extensions can't read.
    public static var widgetDirectory: URL {
        (container(widgetIdentifier) ?? URL.applicationSupportDirectory)
            .appending(path: "denrei-widget", directoryHint: .isDirectory)
    }

    /// The share extension's files: in its own group, which the other extensions can't read.
    public static var shareDirectory: URL {
        (container(shareIdentifier) ?? URL.applicationSupportDirectory)
            .appending(path: "denrei-share", directoryHint: .isDirectory)
    }
}

/// An advisory lock on a file beside `url`, held across processes (the app and its
/// extensions) while `body` runs. Each holder keeps it only for a read and a write, so it is
/// waited for at most `timeout` seconds: the extensions have little time.
public enum FileLock {
    public static func with<T>(_ url: URL, timeout: Duration = .seconds(2), _ body: () throws -> T) throws -> T {
        let path = url.path(percentEncoded: false) + ".lock"
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        let fd = open(path, O_CREAT | O_RDWR | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw CocoaError(.fileWriteUnknown) }
        defer { close(fd) }
        let deadline = ContinuousClock.now + timeout
        while flock(fd, LOCK_EX | LOCK_NB) != 0 {
            guard errno == EWOULDBLOCK || errno == EINTR, ContinuousClock.now < deadline else {
                throw CocoaError(.fileLocking)
            }
            usleep(20_000)
        }
        defer { flock(fd, LOCK_UN) }
        return try body()
    }
}

/// A shared file that exists but can't be used.
public enum SharedFileError: Error, CustomStringConvertible {
    /// It couldn't be read (for example, before the first unlock): left as it is.
    case unreadable(String)
    /// It doesn't hold what it should: moved aside, to `keptAt`, and the next change starts
    /// afresh.
    case invalid(keptAt: String)
    /// The change would make it larger than it may grow.
    case full

    public var description: String {
        switch self {
        case .unreadable(let why): "the file can't be read: \(why)"
        case .invalid(let keptAt): "the file couldn't be read, and was kept aside as \(keptAt)"
        case .full: "the file is full"
        }
    }
}

/// A JSON file shared between processes: every change reads, changes and writes it under the
/// file's lock.
public struct SharedFile<Value: Codable>: Sendable {
    public let url: URL

    public init(url: URL) {
        self.url = url
    }

    /// The stored value; `nil` if there is none or it can't be read.
    public func read() -> Value? {
        (try? Data(contentsOf: url)).flatMap { try? JSONDecoder().decode(Value.self, from: $0) }
    }

    /// The stored value, `nil` only if there is no file. One that can't be read throws, and
    /// one that doesn't decode is moved aside (kept, for a look) and throws.
    func load() throws(SharedFileError) -> Value? {
        let data: Data
        do {
            data = try Data(contentsOf: url)
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile {
            return nil
        } catch {
            throw .unreadable(String(describing: error))
        }
        do {
            return try JSONDecoder().decode(Value.self, from: data)
        } catch {
            let aside = url.appendingPathExtension("invalid-\(unixNow())")
            do {
                try FileManager.default.moveItem(at: url, to: aside)
            } catch {
                throw .unreadable("invalid, and can't be moved aside: \(error)")
            }
            throw .invalid(keptAt: aside.lastPathComponent)
        }
    }

    /// Changes the stored value (`initial` if there is no file) with `change`, and writes it
    /// back if `change` returned true. Throws if the file can't be locked, read or written,
    /// never replacing one it couldn't read, or if it would grow past `maxBytes`.
    @discardableResult
    public func update<T>(
        initial: @autoclosure () -> Value, maxBytes: Int? = nil, _ change: (inout Value) throws -> (save: Bool, result: T)
    ) throws -> T {
        try FileLock.with(url) {
            var value = try load() ?? initial()
            let (save, result) = try change(&value)
            if save { try write(value, maxBytes: maxBytes) }
            return result
        }
    }

    private func write(_ value: Value, maxBytes: Int?) throws {
        let data = try JSONEncoder().encode(value)
        if let maxBytes, data.count > maxBytes {
            // Shrinking is always allowed: only growth past the cap is refused.
            let current = (try? FileManager.default.attributesOfItem(atPath: url.path(percentEncoded: false))[.size] as? Int) ?? 0
            if data.count > current { throw SharedFileError.full }
        }
        // Read by pushes and actions in the background, after the first unlock.
        #if os(iOS)
        try data.write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        #else
        try data.write(to: url, options: .atomic)
        #endif
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        var url = url
        try? url.setResourceValues(values)
    }
}

/// Generic-password items, readable after the first unlock, never leaving this device (not
/// synced, and not restored onto another device from a backup). They live in the keychain
/// access group named by the bundle's `DenreiKeychainGroup`, so the extensions read them too;
/// without that entitlement (an unsigned build), in the process's own group.
public enum Keychain {
    public struct Failure: Error, CustomStringConvertible {
        public var status: OSStatus
        public var description: String { "Keychain error \(status)" }
    }

    static var group: String? {
        (Bundle.main.object(forInfoDictionaryKey: "DenreiKeychainGroup") as? String).flatMap {
            // An unresolved team prefix leaves a name that can't be a group.
            $0.isEmpty || $0.hasPrefix(".") ? nil : $0
        }
    }

    private static func query(_ account: String, group: String?) -> [String: Any] {
        var q: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "denrei",
            kSecAttrAccount as String: account,
        ]
        if let group { q[kSecAttrAccessGroup as String] = group }
        #if os(macOS)
        q[kSecUseDataProtectionKeychain as String] = true
        #endif
        return q
    }

    /// Runs `body` with the shared group, and again without it if the process isn't
    /// entitled to the group.
    private static func shared<T>(_ body: (String?) -> (OSStatus, T)) -> (OSStatus, T) {
        let result = body(group)
        if result.0 == errSecMissingEntitlement, group != nil { return body(nil) }
        return result
    }

    public static func read(_ account: String) throws -> Data? {
        let (status, data) = shared { group -> (OSStatus, Data?) in
            var q = query(account, group: group)
            q[kSecReturnData as String] = true
            q[kSecMatchLimit as String] = kSecMatchLimitOne
            var out: CFTypeRef?
            let status = SecItemCopyMatching(q as CFDictionary, &out)
            return (status, out as? Data)
        }
        if status == errSecItemNotFound { return try moveToGroup(account) }
        guard status == errSecSuccess else { throw Failure(status: status) }
        return data
    }

    /// An item stored before the group existed (in the app's own group) moves to the shared
    /// group, so the extensions can read it. Returns its data, `nil` if there is none.
    private static func moveToGroup(_ account: String) throws -> Data? {
        guard let group else { return nil }
        var q = query(account, group: nil)
        q[kSecReturnData as String] = true
        q[kSecReturnAttributes as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: CFTypeRef?
        let status = SecItemCopyMatching(q as CFDictionary, &out)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let item = out as? [String: Any], let data = item[kSecValueData as String] as? Data
        else { throw Failure(status: status) }
        guard let old = item[kSecAttrAccessGroup as String] as? String, old != group else { return data }
        var add = query(account, group: group)
        add[kSecValueData as String] = data
        add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        // Not moved (no entitlement, or a full keychain): it stays where it is, still usable
        // by the app.
        guard SecItemAdd(add as CFDictionary, nil) == errSecSuccess else { return data }
        SecItemDelete(query(account, group: old) as CFDictionary)
        return data
    }

    public static func delete(_ account: String) {
        _ = shared { group in (SecItemDelete(query(account, group: group) as CFDictionary), ()) }
        // And a copy from before the group, if any.
        if group != nil { SecItemDelete(query(account, group: nil) as CFDictionary) }
    }

    /// Stores `data`, replacing the item in place, so there is no moment without one. An item
    /// that already holds `data` is left alone.
    public static func write(_ account: String, _ data: Data) throws {
        if try read(account) == data { return }
        let attributes: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        let (status, _) = shared { group -> (OSStatus, Void) in
            var status = SecItemUpdate(query(account, group: group) as CFDictionary, attributes as CFDictionary)
            if status == errSecItemNotFound {
                let q = query(account, group: group).merging(attributes) { _, new in new }
                status = SecItemAdd(q as CFDictionary, nil)
            }
            return (status, ())
        }
        guard status == errSecSuccess else { throw Failure(status: status) }
    }
}

/// The device box key, which opens the pushes hosts seal to this device: the app creates it,
/// and the Notification Service Extension reads it.
public enum DeviceBox {
    public static let account = "device.box"

    /// `nil` before the app has created it.
    public static func load() throws -> P256.KeyAgreement.PrivateKey? {
        try Keychain.read(account).map { try P256.KeyAgreement.PrivateKey(rawRepresentation: $0) }
    }
}

/// The files and settings the app shares with its extensions.
public enum SharedPaths {
    public static var hosts: URL { AppGroup.directory.appending(path: "hosts.json") }
    public static var outbox: URL { AppGroup.directory.appending(path: "outbox.json") }
    public static var alerts: URL { AppGroup.directory.appending(path: "alerts", directoryHint: .isDirectory) }
    public static var seenAlerts: URL { AppGroup.directory.appending(path: "alerts-seen.json") }
    public static var extensionLog: URL { AppGroup.directory.appending(path: "extension-log.txt") }
    /// The sessions that need you, for the attention widget (`SharedSessions`), in the
    /// widgets' own group.
    public static var attention: URL { AppGroup.widgetDirectory.appending(path: "attention.json") }
    /// The sessions the share extension offers (`SharedSessions`), in its own group.
    public static var destinations: URL { AppGroup.shareDirectory.appending(path: "sessions.json") }
    /// What was shared to a session, waiting for the app (`ShareQueue`), in the share
    /// extension's own group.
    public static var shares: ShareQueue { ShareQueue(directory: AppGroup.shareDirectory) }
    /// Shares, and the sessions offered, once kept in the app's group, where the other
    /// extensions could read them: the shares move to the share extension's group, the
    /// sessions go (the app writes them there anew). Run by the app.
    public static func moveOutOfAppGroup() {
        shares.takeOver(ShareQueue(directory: AppGroup.directory))
        try? FileManager.default.removeItem(at: AppGroup.directory.appending(path: "sessions.json"))
    }

    /// Settings the share extension reads (how images are prepared), in its own group's
    /// suite.
    public static var shareDefaults: UserDefaults {
        AppGroup.shareIdentifier.flatMap { UserDefaults(suiteName: $0) } ?? .standard
    }

    /// Settings in the App Group's suite (the process's own defaults without one).
    public static var defaults: UserDefaults {
        AppGroup.identifier.flatMap { UserDefaults(suiteName: $0) } ?? .standard
    }

    /// The setting that makes approvals open the app (with Face ID) instead of offering
    /// their actions on the notification.
    public static let faceIDForApprovals = "faceIDForApprovals"

    /// This device's id (public), which the app keeps here for the extensions: sealed
    /// pushes name it.
    public static var deviceID: KeyID? {
        get { defaults.string(forKey: "deviceID").flatMap { try? KeyID(text: $0) } }
        set { defaults.set(newValue?.text, forKey: "deviceID") }
    }

    /// The paired hosts, as the app stores them: id, keys and name. Entries that can't be
    /// read are skipped.
    public static func pairedHosts(at url: URL = hosts) -> [PairedHost] {
        guard let data = try? Data(contentsOf: url),
              let entries = try? JSONDecoder().decode([Lenient<PairedHost>].self, from: data)
        else { return [] }
        return entries.compactMap(\.value)
    }

    /// A line for the extensions' debug log, which the app shows with its own (no content,
    /// only events and ids). Kept short: the oldest half goes past 32 KiB.
    public static func log(_ line: String, at url: URL = extensionLog) {
        let stamp = ISO8601DateFormatter().string(from: .now)
        try? FileLock.with(url) {
            var text = (try? String(contentsOf: url, encoding: .utf8)) ?? ""
            text += "\(stamp) \(line)\n"
            if text.utf8.count > 32 * 1024 { text = String(text.suffix(text.count / 2)) }
            try text.write(to: url, atomically: true, encoding: .utf8)
        }
    }
}
