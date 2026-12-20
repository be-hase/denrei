import Foundation

/// What the menu shows about the daemon (`{"type":"app","cmd":"status"}`).
public struct DaemonStatus: Sendable, Equatable {
    public enum LocalPath: Sendable, Equatable {
        case up(port: Int?)
        case down
        case unknown
    }

    /// The daemon's connection to the gateway's relay, which carries devices' offers for
    /// the internet path.
    public enum Relay: Sendable, Equatable {
        /// The Mac uses the local network only (`transport.internet = false`).
        case localOnly
        /// No relay runs, for `reason` (no gateway is set, for one).
        case off(reason: String)
        /// Connecting, or waiting to connect again; `reason` says why the last try ended.
        case connecting(reason: String?)
        case connected(since: Date?)
        /// The daemon doesn't report it.
        case unknown
    }

    public var version: String?
    public var localPath: LocalPath
    /// Paired devices that aren't revoked.
    public var devices: Int?
    public var pairingOpen: Bool?
    public var relay: Relay
    /// The latest answer the daemon gathered for the internet path had no address a device
    /// could reach (`internet.no_address`): on a Mac, usually because denrei for Mac may not
    /// use the local network.
    public var internetNoAddress: Bool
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
        pairingOpen: Bool? = nil, relay: Relay = .unknown, internetNoAddress: Bool = false,
        outdated: [Outdated] = [], outdatedPlugins: [Plugin] = []
    ) {
        self.version = version
        self.localPath = localPath
        self.devices = devices
        self.pairingOpen = pairingOpen
        self.relay = relay
        self.internetNoAddress = internetNoAddress
        self.outdated = outdated
        self.outdatedPlugins = outdatedPlugins
    }

    /// Reads the `status` request's output. Field shapes are read leniently: a flag or an
    /// object for the local path, a count or a list for the devices, a word or an object
    /// for the relay state.
    public init(appStatus o: JSONValue) {
        version = o["version"]?.stringValue
        localPath = Self.localPath(o["local"] ?? o["local_path"])
        devices = Self.count(o["devices"] ?? o["paired_devices"])
        pairingOpen = Self.flag(o["pairing"] ?? o["pairing_open"])
        relay = Self.relay(o["relay"])
        internetNoAddress = o["internet"]?["no_address"]?.boolValue == true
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

    /// What the daemon writes for its relay (`relay::RelayStatus`): `local network only`
    /// as the reason it is off means the local-only mode.
    static func relay(_ v: JSONValue?) -> Relay {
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
        let reason = detail["reason"]?.stringValue
        switch state {
        case "off":
            if reason == "local network only" { return .localOnly }
            return .off(reason: reason ?? Self.unknownReason)
        case "connecting": return .connecting(reason: reason)
        case "connected": return .connected(since: date(detail["since"]))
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
