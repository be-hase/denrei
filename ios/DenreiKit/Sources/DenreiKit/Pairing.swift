import CryptoKit
import Foundation
import Network
import Synchronization

/// A pairing link, from the QR code `denrei pair` shows (docs/spec/06-security.md#pairing):
///
///     denrei://pair?v=2&host=<host_id>&hk=<host signing key>&bk=<host box key>&t=<ticket>
///
/// Parameters this version doesn't know are ignored. The pairing grant `g` (for pairing over
/// the internet path) is read and kept.
public struct PairingLink: Sendable {
    public enum ParseError: Error, Equatable, Sendable, CustomStringConvertible {
        case notAPairingLink
        case unsupportedVersion
        case missing(String)
        case invalid(String)
        /// `host` is not the id of `hk`.
        case hostMismatch

        public var description: String {
            switch self {
            case .notAPairingLink: "not a Denrei pairing link"
            case .unsupportedVersion: "unsupported pairing link version (update the app)"
            case .missing(let field): "the link has no \(field)"
            case .invalid(let field): "the link has an invalid \(field)"
            case .hostMismatch: "the host id does not match its key"
            }
        }
    }

    public let hostID: KeyID
    /// The host's signing key, pinned from here on.
    public let hostKey: P256.Signing.PublicKey
    /// The key sealed commands are encrypted to. The daemon's answer must name the same one.
    public let boxKey: P256.KeyAgreement.PublicKey
    /// The 32-byte ticket secret `T`.
    public let ticket: Data
    /// The pairing grant (`g`): it lets the pairing relay key derived from `T`
    /// (`RelayMessage.pairRelayKey`) reach the host through the relay while the ticket is
    /// open. Absent when the Mac has no relay.
    public let grant: Signed?

    public init(_ text: String) throws(ParseError) {
        guard let parts = URLComponents(string: text.trimmingCharacters(in: .whitespacesAndNewlines)),
              parts.scheme?.lowercased() == "denrei", parts.host == "pair"
        else { throw .notAPairingLink }
        var query: [String: String] = [:]
        for item in parts.queryItems ?? [] {
            guard query[item.name] == nil else { throw .invalid(item.name) }
            query[item.name] = item.value ?? ""
        }
        func field(_ name: String) throws(ParseError) -> String {
            guard let value = query[name], !value.isEmpty else { throw .missing(name) }
            return value
        }
        guard try field("v") == "2" else { throw .unsupportedVersion }
        do {
            hostKey = try P256.Signing.PublicKey(sec1: Base64URL.decode(try field("hk")))
        } catch {
            throw error as? ParseError ?? .invalid("hk")
        }
        do {
            hostID = try KeyID(text: try field("host"))
        } catch {
            throw error as? ParseError ?? .invalid("host")
        }
        guard hostID == KeyID(publicKey: hostKey) else { throw .hostMismatch }
        do {
            boxKey = try P256.KeyAgreement.PublicKey(sec1: Base64URL.decode(try field("bk")))
        } catch {
            throw error as? ParseError ?? .invalid("bk")
        }
        // The host's box key is a key of its own, never its signing key.
        guard boxKey.x963Representation != hostKey.x963Representation else { throw .invalid("bk") }
        do {
            ticket = try Base64URL.decode(try field("t"))
        } catch {
            throw error as? ParseError ?? .invalid("t")
        }
        guard ticket.count == 32 else { throw .invalid("t") }
        if let g = query["g"] {
            guard let signed = try? Signed(dotted: g) else { throw .invalid("g") }
            grant = signed
        } else {
            grant = nil
        }
    }

    /// The Bonjour instance name the daemon announces while this link's ticket is open.
    public var pairingTag: String { LocalTags.pairing(ticket: ticket) }
}

/// The device's keys, as the client uses them. The signing key may live in the Secure
/// Enclave and the box key in the Keychain.
public struct DeviceKeys: Sendable {
    public let signer: any MessageSigner
    /// The key that opens what the host seals to this device: the relay's replies.
    public let box: P256.KeyAgreement.PrivateKey

    public init(signer: any MessageSigner, box: P256.KeyAgreement.PrivateKey) {
        self.signer = signer
        self.box = box
    }

    /// The public key the host seals its replies to.
    public var boxKey: P256.KeyAgreement.PublicKey { box.publicKey }

    public var id: KeyID { KeyID(publicKey: signer.publicKey) }
}

/// Device keys held in memory, for tools and tests. Codable as base64url raw private keys,
/// so whoever stores them must keep the result secret.
public struct SoftwareDeviceKeys: Codable, Sendable {
    public let signing: P256.Signing.PrivateKey
    public let box: P256.KeyAgreement.PrivateKey

    public init(signing: P256.Signing.PrivateKey = .init(), box: P256.KeyAgreement.PrivateKey = .init()) {
        self.signing = signing
        self.box = box
    }

    public var deviceKeys: DeviceKeys { DeviceKeys(signer: signing, box: box) }

    private enum CodingKeys: String, CodingKey {
        case signing = "sign_secret"
        case box = "box_secret"
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        signing = try .init(rawRepresentation: Base64URL.decode(c.decode(String.self, forKey: .signing)))
        box = try .init(rawRepresentation: Base64URL.decode(c.decode(String.self, forKey: .box)))
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(Base64URL.encode(signing.rawRepresentation), forKey: .signing)
        try c.encode(Base64URL.encode(box.rawRepresentation), forKey: .box)
    }
}

/// A host this device is paired with: what it needs to find and connect to it again.
public struct PairedHost: Codable, Sendable {
    /// The host id, always the id of `key`.
    public let id: KeyID
    /// The host's signing key, pinned at pairing.
    public let key: P256.Signing.PublicKey
    /// A display name, which the user may change.
    public var name: String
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
    /// lasts longest of those received (`update(grant:device:)`).
    public internal(set) var grant: Signed?
    /// This device's enrollment with the host (its `added_at`, ms), from `paired` and every
    /// `welcome`: each sealed message to the host carries it. `nil` for a host stored
    /// without one, to which no sealed message goes until a `welcome` gives it
    /// (docs/spec/05-protocol.md#sealed-one-shot-messages).
    public internal(set) var enrollment: Int64?
    /// The host uses the local network only, as its last `welcome` said: the device doesn't
    /// use its grant (`usableGrant`), so it doesn't try the internet path.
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

    /// Keeps the enrollment a `welcome` names: the daemon's current one for this device, so
    /// any change replaces it. True if it changed.
    public mutating func update(enrollment new: Int64?) -> Bool {
        guard let new, new != enrollment else { return false }
        enrollment = new
        // The host knows nothing of what it was told in another one.
        notifyTold = []
        return true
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

    /// The grant, if it is the host's own for `device`.
    func opened(grant signed: Signed?, device: P256.Signing.PublicKey) -> Grant? {
        signed.flatMap { try? Grant($0, host: key, sender: device, purpose: .peer) }
    }

    /// Keeps a grant from the pairing answer or a `welcome`, if it is the host's own for
    /// `device`, valid, and lasts longer than the one held. True if it changed.
    @discardableResult
    public mutating func update(grant signed: Signed?, device: P256.Signing.PublicKey, now: UInt64 = unixNow()) -> Bool {
        guard let new = opened(grant: signed, device: device), new.valid(at: now) else { return false }
        if let held = opened(grant: grant, device: device), held.expires >= new.expires { return false }
        grant = new.signed
        return true
    }

    /// The grant for this device, if it can be used now: never while the host uses the local
    /// network only.
    public func usableGrant(device: P256.Signing.PublicKey, now: UInt64 = unixNow()) -> Signed? {
        guard !localOnly, let held = opened(grant: grant, device: device), held.valid(at: now) else { return nil }
        return held.signed
    }

    /// Sets the grant as stored, without the checks of `update(grant:device:now:)`: for
    /// restoring a stored host.
    public mutating func restore(grant signed: Signed?) {
        grant = signed
    }

    /// The tags to look for on the local network now, if the discovery key is known.
    public var discoveryTags: [String] {
        discoveryKey.map { LocalTags.discovery(key: $0) } ?? []
    }

    /// Sets the discovery key as stored, without the epoch check of
    /// `update(discoveryKey:)`: for restoring a stored host.
    public mutating func restore(discoveryKey key: Data?, epoch: UInt64) {
        discoveryKey = key
        discoveryEpoch = key == nil ? 0 : epoch
    }

    /// Keeps a discovery key from `welcome` or `host`, if its epoch is higher than the one
    /// held: an equal epoch is the same key, and a lower one a key the host has replaced. True
    /// if it changed, so the caller knows to store the host again.
    public mutating func update(discoveryKey new: DiscoveryKey?) -> Bool {
        guard let new, new.key.count == 32, new.epoch > discoveryEpoch else { return false }
        discoveryKey = new.key
        discoveryEpoch = new.epoch
        return true
    }

    /// This host paired again as `new`, keeping what the stored copy knows unless the
    /// answer (which may have been delayed) has something newer, by the usual rules: the
    /// discovery key unless the answer's epoch is higher, and the last address and the
    /// addresses when the answer has none. The answer's grant is the new enrollment's.
    public func pairedAgain(as new: PairedHost) -> PairedHost {
        var merged = new
        if discoveryKey != nil, discoveryEpoch >= new.discoveryEpoch {
            merged.restore(discoveryKey: discoveryKey, epoch: discoveryEpoch)
        }
        if new.lastAddress == nil { merged.lastAddress = lastAddress }
        if new.addresses.isEmpty { merged.addresses = addresses }
        // The user's own choice outlasts a new pairing.
        merged.hubLinkOff = hubLinkOff
        merged.notifyOn = notifyOn
        // Whether the Mac is local only, the pairing answer doesn't say: the new pairing may
        // be one over the internet, so it isn't carried over, and the next `welcome` says.
        return merged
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

    /// Keeps the address the host was just reached at. True if it changed.
    public mutating func update(reachedAt address: String?) -> Bool {
        guard let address, address != lastAddress else { return false }
        lastAddress = address
        return true
    }

    private enum CodingKeys: String, CodingKey {
        case id, key, name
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

/// Pairing a new device from a link:
///
///     let pairing = try await Pairing.start(link, keys: keys, name: "My iPhone", model: "iPhone18,1")
///     show(pairing.words, pairing.hostName) // the user compares them with the Mac's
///     try await pairing.confirm()           // they match
///     let host = try await pairing.outcome()
///
/// `start` looks for the link's pairing tag on the local network, runs the pairing
/// handshake (the host key from the link is pinned) and sends the device's keys with a
/// proof of possession; it returns once the Mac shows the words too (`pair.host`). The
/// daemon answers once the words are confirmed on both sides, in either order (up to
/// 5 minutes). Dropping the pairing closes its connection, which cancels it.
public struct Pairing: Sendable {
    /// How long to look for the Mac on the local network.
    public static let browseTimeout: Duration = .seconds(10)

    /// The six fingerprint words, the same as those shown at the Mac.
    public let words: [String]
    /// The Mac's name, as it gives it with the words (`pair.host`).
    public let hostName: String
    public let link: PairingLink
    let session: ChannelSession
    /// This device's signing key: the sender of the Mac app's address in the answer.
    let device: P256.Signing.PublicKey
    private let answer: Answer

    /// The daemon's answer, read from the start: so a `paired` that crosses a cancel is
    /// still seen. Its end closes the connection, and so does dropping it.
    private final class Answer: Sendable {
        let reader: Task<Result<PairedHost, ConnectionError>, Never>
        let confirmed: Confirmed

        init(_ reader: Task<Result<PairedHost, ConnectionError>, Never>, confirmed: Confirmed) {
            self.reader = reader
            self.confirmed = confirmed
        }

        deinit { reader.cancel() }
    }

    /// The decision on this device: Words match (only then may the daemon say `paired`,
    /// and then it may even after a cancel), and whether it was given up since (then Words
    /// match no longer goes out).
    private final class Confirmed: Sendable {
        let value = Mutex((confirmed: false, cancelled: false))
    }

    init(words: [String], hostName: String, link: PairingLink, session: ChannelSession, device: P256.Signing.PublicKey) {
        self.words = words
        self.hostName = hostName
        self.link = link
        self.session = session
        self.device = device
        let confirmed = Confirmed()
        answer = Answer(
            Task { [session] in await Self.read(session, link: link, device: device, confirmed: confirmed) },
            confirmed: confirmed)
    }

    /// How long the local path has to find the pairing tag before the internet path starts
    /// too (docs/spec/06-security.md#pairing).
    public static let internetAfter: Duration = .seconds(2)

    /// Pairs with the daemon announcing the link's pairing tag on the local network, and,
    /// when the link has a pairing grant (`g`) and `internet` is given, over the internet
    /// path if the tag doesn't show up within `internetAfter` or a local candidate fails. A candidate that fails (another
    /// service under the same name, a stale announcement) is skipped: only the handshake with
    /// the pinned host key counts. The ticket goes to the first path whose handshake the
    /// daemon takes: so a path wins only with the daemon's `pair.host` on its channel, and
    /// only then is the other path closed.
    /// `progress` tells whether the ticket may have gone out, which would make the link useless
    /// whatever happens next.
    public static func start(
        _ link: PairingLink, keys: DeviceKeys, name: String, model: String, browsing timeout: Duration = browseTimeout,
        progress: Progress? = nil, internet: InternetPath? = nil,
        internetAfter: Duration = internetAfter
    ) async throws(ConnectionError) -> Pairing {
        let internetPath: (@Sendable () async throws(ConnectionError) -> Pairing)? =
            if let internet, link.grant != nil {
                { () throws(ConnectionError) -> Pairing in
                    try await internet.pair(link, keys: keys, name: name, model: model, progress: progress)
                }
            } else {
                nil
            }
        let (pairing, isLocal) = try await PathChoice.first(
            internetAfter: internetAfter,
            local: { search throws(ConnectionError) -> Pairing in
                try await LocalPath.first(tags: [link.pairingTag], timeout: timeout, held: { search.internetTrying }) {
                    endpoint throws(ConnectionError) in
                    if case .service = endpoint { search.found() }
                    do throws(ConnectionError) {
                        // Only one path wins the ticket: the daemon's `pair.host` says it was this one.
                        return try await start(link, keys: keys, name: name, model: model, at: endpoint, progress: progress)
                    } catch {
                        // The Mac's own word settles it: the internet path can't do better.
                        if !error.settles { search.failed() }
                        throw error
                    }
                }
            },
            internet: internetPath,
            discard: { await $0.cancel() })
        // The local path took the ticket: an internet attempt kept for it is of no use.
        if isLocal { internet?.ticketTaken(link) }
        return pairing
    }

    /// The daemon takes the pairing request, and names its Mac, within about 1 s.
    static let hostWithin: Duration = .seconds(5)
    /// How long a decision (Words match, or a cancel) has to be written.
    static let sendWithin: Duration = .seconds(5)
    /// How long a cancel after Words match waits for a `paired` that may have crossed it:
    /// as long as the daemon may take to write its answer. One that took the cancel answers
    /// at once, or closes the channel, which ends the wait.
    static let crossingWithin: Duration = .seconds(20)

    /// How far a pairing attempt got.
    public final class Progress: Sendable {
        private let sending = Mutex(false)

        public init() {}

        /// The handshake's M3, which carries the single-use ticket, may have been handed to
        /// the network: then the link may not pair again. Set before the attempt's last
        /// cancellation check, so false after cancelling means M3 never left.
        public var ticketMayBeUsed: Bool { sending.withLock { $0 } }

        func markSendingTicket() { sending.withLock { $0 = true } }
    }

    /// Pairs with the daemon at a known address, such as `127.0.0.1:port` during development.
    public static func start(
        _ link: PairingLink, keys: DeviceKeys, name: String, model: String, at endpoint: NWEndpoint,
        progress: Progress? = nil
    ) async throws(ConnectionError) -> Pairing {
        let transport = try await TCPTransport.connect(to: endpoint)
        return try await start(link, keys: keys, name: name, model: model, over: transport, progress: progress)
    }

    /// Runs the pairing handshake, sends the pairing request and waits for `pair.host`. A
    /// cancelled task stops before M3, which would use up the single-use ticket, and before
    /// the request. Given up once the request went out (cancelled, or no `pair.host` in
    /// time), it tells the daemon with `pair.confirm` `ok: false` before closing, as a cancel
    /// does: the Mac may be showing the words already.
    static func start(
        _ link: PairingLink, keys: DeviceKeys, name: String, model: String, over transport: any FrameTransport,
        timers: ChannelTimers = ChannelTimers(), progress: Progress? = nil
    ) async throws(ConnectionError) -> Pairing {
        /// The channel, once the request has gone out and until the daemon has answered it.
        var requested: ChannelSession?
        do throws(ConnectionError) {
            let session = try await ChannelSession.open(
                over: transport, mode: .pairing, hostKey: link.hostKey, deviceID: keys.id, auth: .ticket(link.ticket),
                timers: timers, sendingM3: { progress?.markSendingTicket() })
            let proof: Data
            do throws(DenreiError) { proof = try PairingProof.make(signer: keys.signer, th3: session.th3) } catch { throw .channel(error) }
            try transport.checkCancellation()
            try await session.send(PairRequest(
                name: name, model: model, signKey: Base64URL.encode(keys.signer.publicKey.sec1),
                boxKey: Base64URL.encode(keys.boxKey.x963Representation), proof: Base64URL.encode(proof)))
            requested = session
            // Written, or this candidate failed.
            try await withDeadline(transport, timers.handshake, "the pairing request") { () async throws(ConnectionError) in
                try await session.flush()
            }
            // The Mac shows the words now: only then is it the one.
            let json = try await withDeadline(transport, hostWithin, "the Mac to take the pairing request") {
                () async throws(ConnectionError) -> Data in
                try await session.nextMessage()
            }
            let host: PairHost
            do { host = try JSONDecoder().decode(PairHost.self, from: json) } catch {
                if let response = try? JSONDecoder().decode(PairResponse.self, from: json), !response.ok {
                    // The daemon ended it: nothing to tell it.
                    requested = nil
                    throw Self.refusal(response)
                }
                throw .unexpected("expected pair.host from the daemon")
            }
            // A daemon of revisions this app doesn't speak: the pairing is given up, as a
            // cancel is (the Mac may be showing the words).
            if let side = Revisions.outdated(daemon: host.revisions, name: host.name) { throw .outdated(side) }
            if Task.isCancelled { throw .closed }
            return Pairing(
                words: session.fingerprint, hostName: host.name, link: link, session: session,
                device: keys.signer.publicKey)
        } catch {
            guard let session = requested else {
                transport.close(error)
                throw error
            }
            // In a task of its own, as this one may be cancelled, but waited for, so the caller
            // that owns the transport doesn't close it first. A transport the deadline for
            // `pair.host` closed takes nothing: the daemon sees the device leave.
            // A cancel for the Mac's revisions says which side is too old.
            let outdated: ConnectionError.Outdated? = if case .outdated(let side) = error { side } else { nil }
            await Task {
                try? await withDeadline(transport, sendWithin, "the cancel to go out") { () async throws(ConnectionError) in
                    try await session.send(PairConfirm(ok: false, outdated: outdated))
                    try await session.flush()
                }
                transport.close(error)
            }.value
            throw error
        }
    }

    /// The user tapped Words match: tells the daemon. The answer then comes once the Mac
    /// has confirmed too (`outcome()`).
    public func confirm() async throws(ConnectionError) {
        // Set first: once it may have gone out, a `paired` may come even after a cancel. Not
        // after a cancel, which then stays the decision.
        let taken = answer.confirmed.value.withLock { state -> Bool in
            guard !state.cancelled else { return false }
            state.confirmed = true
            return true
        }
        guard taken else { throw .closed }
        try await withDeadline(Self.sendWithin, "the confirmation to go out", onTimeout: { [session] reason in
            Task { await session.end(reason) }
        }) { () async throws(ConnectionError) in
            try await session.send(PairConfirm(ok: true))
            try await session.flush()
        }
    }

    /// Waits for the daemon's answer, then closes the pairing connection. Cancelling the task
    /// that waits closes it too, without telling the daemon (`cancel()` does).
    public func outcome() async throws(ConnectionError) -> PairedHost {
        let reader = answer.reader
        let result = await withTaskCancellationHandler { await reader.value } onCancel: { reader.cancel() }
        return try result.get()
    }

    /// Gives up: tells the daemon (best effort), then closes the pairing connection. After
    /// Words match the Mac's confirmation may have crossed the cancel: the host it paired,
    /// if its `paired` comes within a moment, which the caller unpairs again (the Mac has
    /// stored it).
    @discardableResult
    public func cancel() async -> PairedHost? {
        let confirmed = answer.confirmed.value.withLock { state -> Bool in
            state.cancelled = true
            return state.confirmed
        }
        let reader = answer.reader
        try? await withDeadline(Self.sendWithin, "the cancel to go out", onTimeout: { [session] reason in
            Task { await session.end(reason) }
        }) { () async throws(ConnectionError) in
            try await session.send(PairConfirm(ok: false))
            try await session.flush()
        }
        var crossed: PairedHost?
        if confirmed {
            crossed = await withTaskGroup(of: PairedHost?.self) { group in
                group.addTask { try? await reader.value.get() }
                group.addTask {
                    try? await Task.sleep(for: Self.crossingWithin)
                    return nil
                }
                let first = await group.next() ?? nil
                // Ends the wait for the answer, if it is still on.
                reader.cancel()
                group.cancelAll()
                return first
            }
        }
        reader.cancel()
        await session.close()
        return crossed
    }

    /// Reads the daemon's answer, then closes the connection.
    private static func read(
        _ session: ChannelSession, link: PairingLink, device: P256.Signing.PublicKey, confirmed: Confirmed
    ) async -> Result<PairedHost, ConnectionError> {
        defer { Task { await session.close() } }
        do throws(ConnectionError) {
            var messages = session.messages.makeAsyncIterator()
            guard let json = try await messages.next() else { throw .closed }
            let host = try paired(json, link: link, device: device, remoteAddress: session.remoteAddress)
            // Both sides confirm: a host paired before the user said the words match is not taken.
            guard confirmed.value.withLock({ $0.confirmed }) else {
                throw .unexpected("the daemon paired before the words were confirmed on this device")
            }
            return .success(host)
        } catch {
            return .failure(error)
        }
    }

    static func paired(
        _ json: Data, link: PairingLink, device: P256.Signing.PublicKey, remoteAddress: String?
    ) throws(ConnectionError) -> PairedHost {
        let response: PairResponse
        do { response = try JSONDecoder().decode(PairResponse.self, from: json) } catch {
            throw .unexpected("expected paired from the daemon")
        }
        guard response.ok, let host = response.host else { throw refusal(response) }
        guard host.id == link.hostID.text else { throw .unexpected("the daemon answered with another host id") }
        guard let boxKey = try? P256.KeyAgreement.PublicKey(sec1: Base64URL.decode(host.boxKey)),
              boxKey.x963Representation == link.boxKey.x963Representation
        else { throw .unexpected("the daemon answered with another box key") }
        // Without it the Mac could be found only at this one address; without its epoch a
        // later key couldn't be told from an older one.
        guard let discoveryKey = DiscoveryKey(key: host.discoveryKey, epoch: host.discoveryEpoch)
        else { throw .unexpected("the daemon's discovery key is missing or invalid") }
        var paired = PairedHost(
            key: link.hostKey, name: host.name, boxKey: link.boxKey, discoveryKey: discoveryKey,
            lastAddress: remoteAddress, enrollment: host.enrollment)
        // Kept if it is the host's own grant for this device; every welcome brings a new one.
        paired.update(grant: host.grant, device: device)
        return paired
    }

    /// What a `paired` with `ok: false` says.
    static func refusal(_ response: PairResponse) -> ConnectionError {
        switch response.code {
        // Cancelled on this device, or else at the Mac.
        case "cancelled":
            if let message = response.message, message.code == "cancelled_on_device" {
                .pairingRefused(message)
            } else {
                .pairingCancelled
            }
        case "expired": .pairingRefused(MacText(ConnectionError.Reason.expired))
        case "outdated":
            switch Refused.error(code: response.code, message: response.message ?? MacText(""), name: nil) {
            case .outdated(let side): .outdated(side)
            default: .pairingRefused(response.message ?? MacText(ConnectionError.Reason.refused))
            }
        default: .pairingRefused(response.message ?? MacText(ConnectionError.Reason.refused))
        }
    }
}
