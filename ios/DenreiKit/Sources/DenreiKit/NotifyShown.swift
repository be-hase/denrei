import CryptoKit
import Foundation

// What the notification extension has, and what it makes of a notification
// (docs/spec/07-ios-app.md#notifications).

/// The app's word to the notification extension, in a keychain group of the two: the key that
/// opens notifications, and of each paired Mac what it takes to check one. Nothing else of the
/// app's: no device keys, addresses or sessions.
public struct NotifyKeys: Codable, Equatable, Sendable {
    public struct Host: Codable, Equatable, Sendable {
        /// The Mac's signing key, SEC1.
        public var key: Data
        public var name: String
        public var enrollment: Int64
        /// What the user wants to be told: the Mac may not know it yet.
        public var on: [NotifyGroup]

        public init(key: Data, name: String, enrollment: Int64, on: [NotifyGroup]) {
            self.key = key
            self.name = name
            self.enrollment = enrollment
            self.on = on
        }
    }

    /// This device's id.
    public var device: String
    /// The notification key pair's private half.
    public var key: Data
    /// The app's lock is on: no titles.
    public var locked: Bool
    /// By host id.
    public var hosts: [String: Host]

    public init(device: KeyID, key: P256.KeyAgreement.PrivateKey, locked: Bool, hosts: [String: Host]) {
        self.device = device.text
        self.key = key.rawRepresentation
        self.locked = locked
        self.hosts = hosts
    }

    private static let account = "notify"

    /// `nil` when no Mac was ever to notify this device.
    public static func load() throws -> NotifyKeys? {
        try Keychain.read(account, in: .notify).map { try JSONDecoder().decode(NotifyKeys.self, from: $0) }
    }

    public func save() throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys  // the same encodes the same: not written again
        try Keychain.write(Self.account, encoder.encode(self), in: .notify)
    }

    /// Opens a notification as it arrived. Throws unless a paired Mac, in its current
    /// enrollment, made it for this device.
    public func open(_ notification: NotifyPayload) throws(DenreiError) -> NotifyContent {
        guard let host = hosts[notification.host] else { throw .malformed("notification host") }
        let key: P256.KeyAgreement.PrivateKey
        do { key = try .init(rawRepresentation: self.key) } catch { throw .encoding("private key") }
        let hostKey = try P256.Signing.PublicKey(sec1: host.key)
        guard KeyID(publicKey: hostKey).text == notification.host else { throw .malformed("notification host") }
        let content = try NotifyContent.open(
            notification.message, host: hostKey, device: KeyID(text: device), key: key)
        guard content.enrollment == host.enrollment else { throw .malformed("notification enrollment") }
        return content
    }
}

/// What a push carries for the app: whose it is, and the message only this device opens.
public struct NotifyPayload: Equatable, Sendable {
    public let host: String
    public let message: String

    /// From a notification's `userInfo`; `nil` when it isn't one of a Mac's.
    public init?(_ userInfo: [AnyHashable: Any]) {
        guard let denrei = userInfo["denrei"] as? [String: Any], let host = denrei["host"] as? String,
              let message = denrei["message"] as? String
        else { return nil }
        self.host = host
        self.message = message
    }
}

/// What a notification shows in place of the text it came with.
public struct NotifyShown: Equatable, Sendable {
    public struct Words: Equatable, Sendable {
        public let title: String
        public let body: String
    }

    /// `nil`: the text it came with, "Something needs you in Denrei", stays.
    public let words: Words?
    public let sound: Bool

    static let asItCame = NotifyShown(words: nil, sound: true)

    /// How old an event may be, in seconds: APNs keeps a notification for a day.
    static let oldest: UInt64 = 2 * 86_400

    /// What `notification` shows. `seen` tells of an event whether it was shown before, and
    /// keeps it.
    public static func make(
        _ notification: NotifyPayload?, keys: NotifyKeys?, now: UInt64 = unixNow(), seen: (String) -> Bool
    ) -> NotifyShown {
        guard let notification, let keys, let content = try? keys.open(notification), let host = keys.hosts[notification.host],
              let reason = content.reason, now < content.t || now - content.t < oldest
        else { return asItCame }
        // Turned off, and the Mac not told yet: it can't be held back here, only kept quiet.
        guard host.on.contains(reason.group) else { return NotifyShown(words: nil, sound: false) }
        let title = keys.locked ? nil : content.title.flatMap { $0.isEmpty ? nil : $0 }
        return NotifyShown(words: Words(title: title ?? host.name, body: reason.words), sound: !seen(content.event))
    }
}

extension NotifyContent.Reason {
    /// What the notification says of it.
    var words: String {
        switch self {
        case .approval: String(localized: "Waiting for your approval", bundle: .module)
        case .question: String(localized: "Has a question for you", bundle: .module)
        case .failed: String(localized: "Stopped by an error", bundle: .module)
        case .undelivered: String(localized: "An instruction wasn't delivered", bundle: .module)
        case .done: String(localized: "Work finished", bundle: .module)
        }
    }
}

/// The events shown, so that one told twice (the answer to the first try was lost) makes a
/// sound once: kept two days, the latest 256.
public struct NotifySeen: Codable, Equatable, Sendable {
    static let most = 256
    struct Event: Codable, Equatable, Sendable {
        let id: String
        /// When it was shown first. Unix time, seconds.
        let at: UInt64
    }

    /// In the order they were shown.
    private(set) var events: [Event] = []

    public init() {}

    /// Whether `event` was shown before. It counts as shown from now on.
    public mutating func take(_ event: String, now: UInt64 = unixNow()) -> Bool {
        events.removeAll { $0.at < now && now - $0.at >= NotifyShown.oldest }
        if events.contains(where: { $0.id == event }) { return true }
        events.append(Event(id: event, at: now))
        events.removeFirst(max(0, events.count - Self.most))
        return false
    }

    /// `take` on the file that the extension keeps them in, in its own container. One that can't
    /// be read or written counts as not shown.
    public static func take(_ event: String, in file: SharedFile<NotifySeen>) -> Bool {
        (try? file.update(initial: NotifySeen()) { seen in
            let shown = seen.take(event)
            return (!shown, shown)
        }) ?? false
    }
}
