import CryptoKit
import Foundation

/// A host this device is paired with: what it needs to find and connect to it again. The device
/// core (daemon/crates/denrei-device) keeps it up to date, in the same JSON.
public struct PairedHost: Codable, Sendable {
    /// The host id, always the id of `key`.
    public let id: KeyID
    /// The host's signing key, pinned at pairing.
    public let key: P256.Signing.PublicKey
    /// The Mac's own name, as it said it last.
    public var name: String
    /// What the user calls it on this device, instead of its own name.
    public var alias: String?
    /// The name the user sees.
    public var shownName: String { alias ?? name }
    /// The key sealed commands are encrypted to.
    public let boxKey: P256.KeyAgreement.PublicKey
    /// The 32-byte secret behind the host's Bonjour tags. The host replaces it when another
    /// device is revoked; `welcome` and `host` carry the current one. `nil` for a host stored
    /// without one, which can then be reached only at its last address.
    public internal(set) var discoveryKey: Data?
    /// The epoch of `discoveryKey`: only a key of a higher epoch replaces it. 0 for a key
    /// stored without one.
    public internal(set) var discoveryEpoch: UInt64
    /// Where the host was last reached (`ip:port`), tried when no tag answers.
    public var lastAddress: String?
    /// The host's own addresses on its local path (`ip:port`, `[ip]:port`), as its latest
    /// `welcome` gave them (`update(addresses:)`): what links it to a hub
    /// (docs/spec/04-transport.md#through-a-hub). Kept with `lastAddress`.
    public var addresses: [String] = []
    /// The host's grant for this device on the relay (sender: the device key), the one that
    /// lasts longest of those received.
    public internal(set) var grant: Signed?
    /// This device's enrollment with the host (its `added_at`, ms), from `paired` and every
    /// `welcome`: each sealed message to the host carries it. `nil` for a host stored
    /// without one, to which no sealed message goes until a `welcome` gives it
    /// (docs/spec/05-protocol.md#sealed-one-shot-messages).
    public internal(set) var enrollment: Int64?
    /// The host uses the local network only, as its last `welcome` said: the device doesn't
    /// use its grant, so it doesn't try the internet path.
    public internal(set) var localOnly = false
    /// The host relays channels to other Macs on its network, as its last `welcome` said
    /// (`host.hub`, docs/spec/04-transport.md#through-a-hub).
    public internal(set) var hub = false
    /// The user turned off reaching this host through a hub (the row's **Reach Through**).
    public var hubLinkOff = false
    /// The host takes notification addresses, as its last `welcome` said (`host.notify`); `nil`
    /// before one said it to a version of the app that asks.
    public internal(set) var notifies: Bool?
    /// The host, as a hub, passes on the notifications of other Macs (`host.hub_notify`).
    public internal(set) var hubNotifies = false
    /// The notifications the user wants of this host: all, until they turn one off.
    public var notifyOn = Set(NotifyGroup.allCases)
    /// The ones the host was last told of, in this enrollment. Until it is told anew, it goes
    /// by these.
    public var notifyTold: Set<NotifyGroup> = []

    public init(
        key: P256.Signing.PublicKey, name: String, boxKey: P256.KeyAgreement.PublicKey, discoveryKey: DiscoveryKey?,
        lastAddress: String? = nil, grant: Signed? = nil, enrollment: Int64? = nil
    ) {
        id = KeyID(publicKey: key)
        self.key = key
        self.name = name
        self.boxKey = boxKey
        self.discoveryKey = discoveryKey?.key
        discoveryEpoch = discoveryKey?.epoch ?? 0
        self.lastAddress = lastAddress
        self.grant = grant
        self.enrollment = enrollment
    }

    /// Keeps what a `welcome` says of the host's internet use. True if it changed.
    public mutating func update(localOnly new: Bool) -> Bool {
        guard new != localOnly else { return false }
        localOnly = new
        return true
    }

    /// Keeps what a `welcome` says of the host's role as a hub. True if it changed.
    public mutating func update(hub new: Bool) -> Bool {
        guard new != hub else { return false }
        hub = new
        return true
    }

    /// Keeps what a `welcome` says of notifications: whether the host sends its own, and those
    /// of other Macs. True if it changed.
    public mutating func update(notifies new: Bool, hubNotifies hub: Bool) -> Bool {
        guard new != notifies || hub != hubNotifies else { return false }
        notifies = new
        hubNotifies = hub
        return true
    }

    /// Sets the grant as stored.
    public mutating func restore(grant signed: Signed?) {
        grant = signed
    }

    /// Sets the discovery key as stored.
    public mutating func restore(discoveryKey key: Data?, epoch: UInt64) {
        discoveryKey = key
        discoveryEpoch = key == nil ? 0 : epoch
    }

    /// Keeps the addresses a `welcome` gives, at most 8, those that are plain literals with a
    /// port (`HubLink.forward`). True if they changed.
    public mutating func update(addresses new: [String]) -> Bool {
        let kept = Array(new.filter { HubLink.forward($0) != nil }.prefix(Self.maxAddresses))
        guard kept != addresses else { return false }
        addresses = kept
        return true
    }

    static let maxAddresses = 8

    private enum CodingKeys: String, CodingKey {
        case id, key, name, alias
        case boxKey = "box_key"
        case discoveryKey = "discovery_key"
        case discoveryEpoch = "discovery_epoch"
        case lastAddress = "last_address"
        case addresses
        case grant
        case enrollment
        case localOnly = "local_only"
        case hub
        case hubLinkOff = "hub_link_off"
        case notifies = "notify"
        case hubNotifies = "hub_notify"
        case notifyOn = "notify_on"
        case notifyTold = "notify_told"
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try KeyID(text: c.decode(String.self, forKey: .id))
        key = try .init(sec1: Base64URL.decode(c.decode(String.self, forKey: .key)))
        name = try c.decode(String.self, forKey: .name)
        alias = try c.decodeIfPresent(String.self, forKey: .alias)
        boxKey = try .init(sec1: Base64URL.decode(c.decode(String.self, forKey: .boxKey)))
        discoveryKey = try c.decodeIfPresent(String.self, forKey: .discoveryKey).map { try Base64URL.decode($0) }
        // A key stored before epochs were kept reads as epoch 0: any key from the host wins.
        discoveryEpoch = discoveryKey == nil ? 0 : try c.decodeIfPresent(UInt64.self, forKey: .discoveryEpoch) ?? 0
        lastAddress = try c.decodeIfPresent(String.self, forKey: .lastAddress)
        addresses = (try? c.decodeIfPresent([String].self, forKey: .addresses)) ?? []
        grant = try? c.decodeIfPresent(Signed.self, forKey: .grant)
        enrollment = try c.decodeIfPresent(Int64.self, forKey: .enrollment)
        localOnly = try c.decodeIfPresent(Bool.self, forKey: .localOnly) ?? false
        hub = try c.decodeIfPresent(Bool.self, forKey: .hub) ?? false
        hubLinkOff = try c.decodeIfPresent(Bool.self, forKey: .hubLinkOff) ?? false
        notifies = try c.decodeIfPresent(Bool.self, forKey: .notifies)
        hubNotifies = try c.decodeIfPresent(Bool.self, forKey: .hubNotifies) ?? false
        func groups(_ key: CodingKeys) -> Set<NotifyGroup>? {
            (try? c.decodeIfPresent([String].self, forKey: key)).map { Set($0.compactMap(NotifyGroup.init)) }
        }
        notifyOn = groups(.notifyOn) ?? Set(NotifyGroup.allCases)
        notifyTold = groups(.notifyTold) ?? []
        guard KeyID(publicKey: key) == id else {
            throw DecodingError.dataCorruptedError(forKey: .id, in: c, debugDescription: "id does not match key")
        }
        guard discoveryKey == nil || discoveryKey?.count == 32 else {
            throw DecodingError.dataCorruptedError(
                forKey: .discoveryKey, in: c, debugDescription: "discovery keys are 32 bytes")
        }
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(id.text, forKey: .id)
        try c.encode(Base64URL.encode(key.sec1), forKey: .key)
        try c.encode(name, forKey: .name)
        try c.encodeIfPresent(alias, forKey: .alias)
        try c.encode(Base64URL.encode(boxKey.x963Representation), forKey: .boxKey)
        try c.encodeIfPresent(discoveryKey.map { Base64URL.encode($0) }, forKey: .discoveryKey)
        if discoveryKey != nil { try c.encode(discoveryEpoch, forKey: .discoveryEpoch) }
        try c.encodeIfPresent(lastAddress, forKey: .lastAddress)
        if !addresses.isEmpty { try c.encode(addresses, forKey: .addresses) }
        try c.encodeIfPresent(grant, forKey: .grant)
        try c.encodeIfPresent(enrollment, forKey: .enrollment)
        if localOnly { try c.encode(true, forKey: .localOnly) }
        if hub { try c.encode(true, forKey: .hub) }
        if hubLinkOff { try c.encode(true, forKey: .hubLinkOff) }
        try c.encodeIfPresent(notifies, forKey: .notifies)
        if hubNotifies { try c.encode(true, forKey: .hubNotifies) }
        if notifyOn != Set(NotifyGroup.allCases) { try c.encode(notifyOn.inOrder, forKey: .notifyOn) }
        if !notifyTold.isEmpty { try c.encode(notifyTold.inOrder, forKey: .notifyTold) }
    }
}
