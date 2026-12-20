import Foundation

/// What the menu shows about the daemon (`{"type":"app","cmd":"status"}`).
public struct DaemonStatus: Sendable, Equatable {
    public enum LocalPath: Sendable, Equatable {
        case up(port: Int?)
        case down
        case unknown
    }

    public enum Push: Sendable, Equatable {
        case none
        case binding
        case bound(expires: Date?)
        case failed(reason: String)
        /// The Mac uses the local network only (`transport.internet = false`): no push
        /// gateway, and no internet path.
        case off
        /// The daemon doesn't report it (it predates the app's requests).
        case unknown
    }

    public var version: String?
    public var localPath: LocalPath
    /// Paired devices that aren't revoked.
    public var devices: Int?
    public var pairingOpen: Bool?
    public var push: Push
    /// Paired devices the daemon refused for their revisions since they last connected.
    public var outdated: [Outdated]
    /// The agents whose plugin's latest hook came from a plugin older than the daemon needs.
    public var outdatedPlugins: [Plugin]

    /// An agent's denrei plugin.
    public enum Plugin: Sendable, Equatable {
        case claude
        case codex
    }

    /// A device the daemon refused: its app is too old for this Mac, or this Mac's app is
    /// too old for it.
    public struct Outdated: Sendable, Equatable {
        public enum TooOld: Sendable, Equatable {
            case device
            case mac
        }

        public var device: String
        public var tooOld: TooOld

        public init(device: String, tooOld: TooOld) {
            self.device = device
            self.tooOld = tooOld
        }
    }

    public init(
        version: String? = nil, localPath: LocalPath = .unknown, devices: Int? = nil,
        pairingOpen: Bool? = nil, push: Push = .unknown, outdated: [Outdated] = [],
        outdatedPlugins: [Plugin] = []
    ) {
        self.version = version
        self.localPath = localPath
        self.devices = devices
        self.pairingOpen = pairingOpen
        self.push = push
        self.outdated = outdated
        self.outdatedPlugins = outdatedPlugins
    }

    /// Reads the `status` request's output. Field shapes are read leniently: a flag or an
    /// object for the local path, a count or a list for the devices, a word or an object
    /// for the push state.
    public init(appStatus o: JSONValue) {
        version = o["version"]?.stringValue
        localPath = Self.localPath(o["local"] ?? o["local_path"])
        devices = Self.count(o["devices"] ?? o["paired_devices"])
        pairingOpen = Self.flag(o["pairing"] ?? o["pairing_open"])
        push = Self.push(o["push"])
        outdated = Self.outdated(o["outdated"])
        outdatedPlugins = Self.outdatedPlugins(o["plugins"])
    }

    /// The plugins the daemon says are too old; one of an agent this version doesn't know is
    /// left out.
    static func outdatedPlugins(_ v: JSONValue?) -> [Plugin] {
        guard case .array(let a)? = v else { return [] }
        return a.compactMap { entry in
            guard entry["outdated"]?.boolValue == true else { return nil }
            switch entry["agent"]?.stringValue {
            case "claude": return .claude
            case "codex": return .codex
            default: return nil
            }
        }
    }

    /// The refused devices; an entry of a side this version doesn't know is left out.
    static func outdated(_ v: JSONValue?) -> [Outdated] {
        guard case .array(let a)? = v else { return [] }
        return a.compactMap { entry in
            guard let device = entry["device"]?.stringValue else { return nil }
            switch entry["too_old"]?.stringValue {
            case "device": return Outdated(device: device, tooOld: .device)
            case "mac": return Outdated(device: device, tooOld: .mac)
            default: return nil
            }
        }
    }

    static func localPath(_ v: JSONValue?) -> LocalPath {
        switch v {
        case .bool(true)?: return .up(port: nil)
        case .bool(false)?, .null?: return .down
        case .int(let port)?: return .up(port: Int(port))
        case .object(let o)?:
            let port = o["port"]?.intValue.map(Int.init)
            if let up = o["up"]?.boolValue ?? o["running"]?.boolValue {
                return up ? .up(port: port) : .down
            }
            return port != nil ? .up(port: port) : .down
        default: return .unknown
        }
    }

    static func count(_ v: JSONValue?) -> Int? {
        switch v {
        case .array(let a)?:
            return a.filter { $0["revoked"]?.boolValue != true }.count
        case .object(let o)?:
            return (o["paired"] ?? o["count"])?.intValue.map(Int.init)
        default:
            return v?.intValue.map(Int.init)
        }
    }

    static func flag(_ v: JSONValue?) -> Bool? {
        switch v {
        case .bool(let b)?: b
        case .null?: false
        case .object(let o)?: o["open"]?.boolValue ?? true
        default: nil
        }
    }

    static let unknownReason = "unknown reason"

    static func push(_ v: JSONValue?) -> Push {
        let state: String?
        var detail: [String: JSONValue] = [:]
        switch v {
        case .string(let s)?:
            state = s
        case .object(let o)?:
            state = o["state"]?.stringValue
            detail = o
        default:
            return .unknown
        }
        switch state {
        case "none": return .none
        case "off": return .off
        case "binding": return .binding
        case "bound":
            return .bound(expires: date(detail["expires_at"] ?? detail["expires"]))
        case "failed":
            let reason =
                (detail["reason"] ?? detail["message"] ?? detail["error"])?.stringValue
                ?? Self.unknownReason
            return .failed(reason: reason)
        default: return .unknown
        }
    }

    /// A time as the daemon writes it: milliseconds or seconds since the epoch, or ISO 8601.
    static func date(_ v: JSONValue?) -> Date? {
        if let n = v?.doubleValue {
            return Date(timeIntervalSince1970: n > 1e11 ? n / 1000 : n)
        }
        if let s = v?.stringValue {
            return try? Date(s, strategy: .iso8601)
        }
        return nil
    }
}

/// A paired device, as `devices.list` reports it.
public struct Device: Sendable, Equatable, Identifiable, Hashable {
    public var id: String
    public var name: String
    public var model: String
    public var addedAt: Date?
    public var lastSeenAt: Date?
    public var revoked: Bool

    public init(
        id: String, name: String, model: String, addedAt: Date?, lastSeenAt: Date?,
        revoked: Bool
    ) {
        self.id = id
        self.name = name
        self.model = model
        self.addedAt = addedAt
        self.lastSeenAt = lastSeenAt
        self.revoked = revoked
    }

    public init?(_ v: JSONValue) {
        guard let id = v["id"]?.stringValue else { return nil }
        self.id = id
        name = v["name"]?.stringValue ?? ""
        model = v["model"]?.stringValue ?? ""
        addedAt = DaemonStatus.date(v["added_at"])
        lastSeenAt = DaemonStatus.date(v["last_seen_at"])
        revoked = v["revoked"]?.boolValue ?? false
    }
}

/// The app's APNs registration, for `push_token`.
public struct PushRegistration: Sendable, Equatable {
    public enum Environment: String, Sendable {
        case sandbox
        case production
    }

    /// The device token, or `nil` when registration failed.
    public var token: Data?
    public var environment: Environment
    /// The app's bundle ID.
    public var topic: String
    public var gateway: String

    public init(token: Data?, environment: Environment, topic: String, gateway: String) {
        self.token = token
        self.environment = environment
        self.topic = topic
        self.gateway = gateway
    }

    public var args: JSONValue {
        var o: [String: JSONValue] = [
            "env": .string(environment.rawValue),
            "topic": .string(topic),
            "gateway": .string(gateway),
        ]
        if let token { o["token"] = .string(Self.hex(token)) }
        return .object(o)
    }

    /// Lowercase hex.
    public static func hex(_ data: Data) -> String {
        let digits = Array("0123456789abcdef".utf8)
        var out = [UInt8]()
        out.reserveCapacity(data.count * 2)
        for b in data {
            out.append(digits[Int(b >> 4)])
            out.append(digits[Int(b & 0x0F)])
        }
        return String(decoding: out, as: UTF8.self)
    }
}

/// A session the daemon knows, as the CLI's `status` reports it.
public struct SessionInfo: Sendable, Equatable, Identifiable {
    public var id: String
    public var agent: String
    public var cwd: String
    public var label: String?
    /// Whether it is connected (rc on).
    public var rc: Bool
    public var turn: String

    public init(id: String, agent: String, cwd: String, label: String?, rc: Bool, turn: String) {
        self.id = id
        self.agent = agent
        self.cwd = cwd
        self.label = label
        self.rc = rc
        self.turn = turn
    }

    public init?(_ v: JSONValue) {
        guard let id = v["id"]?.stringValue else { return nil }
        self.id = id
        agent = v["agent"]?.stringValue ?? ""
        cwd = v["cwd"]?.stringValue ?? ""
        label = v["label"]?.stringValue
        rc = v["rc"]?.boolValue ?? false
        turn = v["turn"]?.stringValue ?? ""
    }

    /// The label, or the last part of the working directory.
    public var title: String {
        if let label, !label.isEmpty { return label }
        let last = cwd.split(separator: "/").last.map(String.init) ?? cwd
        return last.isEmpty ? id : last
    }
}
