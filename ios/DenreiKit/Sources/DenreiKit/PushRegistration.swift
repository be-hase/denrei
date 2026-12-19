import CryptoKit
import Foundation

/// This device's side of push: its APNs registration and binding, and the push addresses it
/// issues to its hosts (docs/spec/04-transport.md#bindings, #push-addresses). A value type
/// the app keeps and stores; the decisions are here so they can be tested.
public struct PushRegistration: Codable, Sendable, Equatable {
    /// The binding `app`, and the slot the device's addresses fill at a host.
    public static let app = "ios"

    /// The APNs token, lowercase hex; `nil` until the app has one.
    public private(set) var token: String?
    /// `sandbox` or `production`.
    public private(set) var env: String
    /// The app's bundle ID, the binding's topic.
    public private(set) var topic: String
    /// The gateway in use; `nil` when there is none.
    public private(set) var gateway: String?
    /// The binding for `token`, as the gateway issued it.
    public private(set) var binding: Signed?
    /// The gateway that issued `binding`. A binding from another one (after a migration)
    /// isn't used: another gateway can't check it.
    public private(set) var bindingGateway: String?
    /// The device-wide counter of issued addresses: the last `gen` used.
    public private(set) var generation: UInt64 = 0
    /// The address issued to each host, by host id.
    public private(set) var issued: [String: Issued] = [:]
    /// The Live Activity push-to-start token, lowercase hex, and its child binding.
    public private(set) var startToken: String?
    public private(set) var startBinding: Signed?
    /// The `sig` of the binding `startBinding` was issued under: a renewed one needs a new
    /// child binding.
    private var startParent: String?
    /// The push-to-start address issued to each host (slot `ios-start`), by host id.
    public var startIssued: [String: Issued] { startAddresses ?? [:] }
    private var startAddresses: [String: Issued]?

    /// An address issued to one host.
    public struct Issued: Codable, Sendable, Equatable {
        public let address: Signed
        public let gen: UInt64
        public let issuedAt: UInt64
        public let expires: UInt64
        /// The `sig` of the binding it was issued with.
        public let bindingSig: String
        /// The newest generation the host has acknowledged.
        public var acked: UInt64

        /// The host hasn't acknowledged it yet.
        public var pending: Bool { acked < gen }

        enum CodingKeys: String, CodingKey {
            case address, gen, expires, acked
            case issuedAt = "issued_at"
            case bindingSig = "binding_sig"
        }
    }

    public init(env: String, topic: String) {
        self.env = env
        self.topic = topic
    }

    enum CodingKeys: String, CodingKey {
        case token, env, topic, gateway, binding, generation, issued
        case bindingGateway = "binding_gateway"
        case startToken = "start_token"
        case startBinding = "start_binding"
        case startParent = "start_parent"
        case startAddresses = "start_issued"
    }

    // MARK: Token and binding

    /// Keeps the app's APNs registration and the gateway it binds at. True if it changed; a
    /// new token or gateway needs a new binding, and new addresses.
    public mutating func set(token: String?, env: String, topic: String, gateway: String?) -> Bool {
        guard token != self.token || env != self.env || topic != self.topic || gateway != self.gateway else {
            return false
        }
        self.token = token
        self.env = env
        self.topic = topic
        self.gateway = gateway
        return true
    }

    /// Forgets the binding: the gateway refused it, so the next one is a fresh binding, not a
    /// renewal.
    public mutating func dropBinding() {
        binding = nil
        bindingGateway = nil
    }

    /// The binding in use: one for the current token, this app and `owner`, not yet expired.
    public func currentBinding(owner: P256.Signing.PublicKey, now: UInt64) -> (signed: Signed, body: BindingBody)? {
        guard let binding, let body = try? binding.decode(BindingBody.self), fits(body, owner: owner), now < body.expires
        else { return nil }
        return (binding, body)
    }

    private func fits(_ body: BindingBody, owner: P256.Signing.PublicKey) -> Bool {
        token != nil && gateway != nil && bindingGateway == gateway && body.token == token && body.app == Self.app
            && body.env == env && body.topic == topic && body.owner == Base64URL.encode(owner.sec1)
    }

    /// Whether to ask for a binding: there is a token, and no binding for it, or one with
    /// fewer than 30 days left.
    public func needsBinding(owner: P256.Signing.PublicKey, now: UInt64) -> Bool {
        guard token != nil else { return false }
        guard let (_, body) = currentBinding(owner: owner, now: now) else { return true }
        return body.expires - now < PushLifetime.renewBefore
    }

    /// Keeps a binding from the current gateway if it is one for the current token and this
    /// device, issued for a recent challenge.
    public mutating func accept(binding: Signed, owner: P256.Signing.PublicKey, now: UInt64) throws(DenreiError) {
        let body = try binding.decode(BindingBody.self)
        let plausible = body.issued <= now + ReplayGuard.clockSkew
            && body.expires <= body.issued + PushLifetime.binding && now < body.expires
        let previous = bindingGateway
        bindingGateway = gateway
        guard fits(body, owner: owner), plausible else {
            bindingGateway = previous
            throw .malformed("a binding for another token or app")
        }
        self.binding = binding
    }

    // MARK: Addresses

    /// This device's address for a host, issued anew as `needsReissue` says. `hostExpires`
    /// is when the host's own address for this device expires, if the device holds a usable
    /// one. `nil` without a binding. `fresh` is true when it was issued now.
    public mutating func address(
        for hostKey: P256.Signing.PublicKey, signer: some MessageSigner, now: UInt64, hostExpires: UInt64? = nil
    ) throws(DenreiError) -> (issued: Issued, fresh: Bool)? {
        guard let (binding, body) = currentBinding(owner: signer.publicKey, now: now) else { return nil }
        let hostID = KeyID(publicKey: hostKey).text
        let current = issued[hostID]
        if let rec = current,
           !Self.needsReissue(rec, bindingSig: binding.sig, bindingExpires: body.expires, now: now, hostExpires: hostExpires) {
            return (rec, false)
        }
        let gen = generation + 1
        let expires = min(now + PushLifetime.address, body.expires)
        let address = try Address.issue(
            owner: signer, binding: binding, sender: hostKey, purpose: .peer, gen: gen, expires: expires)
        let rec = Issued(
            address: address, gen: gen, issuedAt: now, expires: expires, bindingSig: binding.sig,
            acked: current?.acked ?? 0)
        generation = gen
        issued[hostID] = rec
        return (rec, true)
    }

    /// A new address of this device for `hostKey`, with `binding` (a child binding: a Live
    /// Activity's), of the next generation. Stored with the registration by the caller
    /// before it is used.
    public mutating func childAddress(
        binding: Signed, for hostKey: P256.Signing.PublicKey, signer: some MessageSigner, now: UInt64
    ) throws(DenreiError) -> (address: Signed, gen: UInt64, expires: UInt64) {
        let body = try binding.decode(BindingBody.self)
        guard now < body.expires else { throw .malformed("an expired binding") }
        let gen = generation + 1
        let expires = min(now + PushLifetime.address, body.expires)
        let address = try Address.issue(
            owner: signer, binding: binding, sender: hostKey, purpose: .peer, gen: gen, expires: expires)
        generation = gen
        return (address, gen, expires)
    }

    /// A one-off address of this device for `hostKey`, for the Mac's answer to an internet
    /// pairing offer (`reply`): of the next generation, so the host's usual address after
    /// pairing replaces it, but lasting only `PushLifetime.reply` and not kept as the host's
    /// issued address, so a pairing that fails leaves the Mac an address that soon expires.
    /// Stored with the registration by the caller before it is used. `nil` without a
    /// binding.
    public mutating func replyAddress(
        for hostKey: P256.Signing.PublicKey, signer: some MessageSigner, now: UInt64
    ) throws(DenreiError) -> Signed? {
        guard let (binding, body) = currentBinding(owner: signer.publicKey, now: now) else { return nil }
        let gen = generation + 1
        let address = try Address.issue(
            owner: signer, binding: binding, sender: hostKey, purpose: .peer, gen: gen,
            expires: min(now + PushLifetime.reply, body.expires))
        generation = gen
        return address
    }

    // MARK: Push-to-start

    /// The slot of the push-to-start address.
    public static let startSlot = ChildBinding.start

    /// Keeps the push-to-start token. True if it changed: a new one needs a new binding and
    /// new addresses.
    public mutating func set(startToken token: String?) -> Bool {
        guard token != startToken else { return false }
        startToken = token
        startBinding = nil
        return true
    }

    /// The push-to-start binding in use: one for the current token, under the current
    /// binding, not expired.
    public func currentStartBinding(owner: P256.Signing.PublicKey, now: UInt64) -> Signed? {
        guard let startToken, let startBinding, let (parent, _) = currentBinding(owner: owner, now: now),
              startParent == parent.sig, ChildBinding.fits(startBinding, app: ChildBinding.start, token: startToken, parent: parent),
              let body = try? startBinding.decode(BindingBody.self), now < body.expires
        else { return nil }
        return startBinding
    }

    /// Whether to ask for a push-to-start binding: there is a token, and none for it under
    /// the current binding (renewed since, say).
    public func needsStartBinding(owner: P256.Signing.PublicKey, now: UInt64) -> Bool {
        startToken != nil && currentBinding(owner: owner, now: now) != nil
            && currentStartBinding(owner: owner, now: now) == nil
    }

    /// Keeps a push-to-start binding if it fits the token and the current binding.
    public mutating func accept(startBinding binding: Signed, owner: P256.Signing.PublicKey, now: UInt64) throws(DenreiError) {
        guard let startToken, let (parent, _) = currentBinding(owner: owner, now: now),
              ChildBinding.fits(binding, app: ChildBinding.start, token: startToken, parent: parent)
        else { throw .malformed("a binding for another token or app") }
        startBinding = binding
        startParent = parent.sig
    }

    /// This device's push-to-start address for a host, issued anew as `address(for:)` does;
    /// `nil` without a push-to-start binding.
    public mutating func startAddress(
        for hostKey: P256.Signing.PublicKey, signer: some MessageSigner, now: UInt64, hostExpires: UInt64? = nil
    ) throws(DenreiError) -> (issued: Issued, fresh: Bool)? {
        guard let binding = currentStartBinding(owner: signer.publicKey, now: now),
              let body = try? binding.decode(BindingBody.self)
        else { return nil }
        let hostID = KeyID(publicKey: hostKey).text
        let current = startIssued[hostID]
        if let rec = current,
           !Self.needsReissue(rec, bindingSig: binding.sig, bindingExpires: body.expires, now: now, hostExpires: hostExpires) {
            return (rec, false)
        }
        let (address, gen, expires) = try childAddress(binding: binding, for: hostKey, signer: signer, now: now)
        let rec = Issued(
            address: address, gen: gen, issuedAt: now, expires: expires, bindingSig: binding.sig,
            acked: current?.acked ?? 0)
        startAddresses = startIssued.merging([hostID: rec]) { _, new in new }
        return (rec, true)
    }

    /// The push-to-start address for a host that it hasn't acknowledged, if still current.
    public func pendingStart(for hostID: KeyID, owner: P256.Signing.PublicKey, now: UInt64) -> Issued? {
        guard let rec = startIssued[hostID.text], rec.pending, now < rec.expires,
              currentStartBinding(owner: owner, now: now)?.sig == rec.bindingSig
        else { return nil }
        return rec
    }

    /// Whether to issue a new address in place of `rec`:
    /// - its binding changed, or it expired;
    /// - it lasts longer than a new one may (one issued for longer by an earlier version):
    ///   replaced at once, so that it stops sooner;
    /// - less than a third of its lifetime is left, and a new one would last longer;
    /// - it expires before the host's address for this device (`hostExpires`), and a new one
    ///   would last longer: the host renews its address while it can still push it to this
    ///   device, so this device's own must outlast the host's. At most once a day, so that
    ///   clocks that differ don't make it issue one on every call.
    static func needsReissue(
        _ rec: Issued, bindingSig: String, bindingExpires: UInt64, now: UInt64, hostExpires: UInt64? = nil
    ) -> Bool {
        if rec.bindingSig != bindingSig || now >= rec.expires { return true }
        if rec.expires > now + PushLifetime.address { return true }
        let longer = min(now + PushLifetime.address, bindingExpires) > rec.expires
        let life = rec.expires - min(rec.issuedAt, rec.expires)
        let left = rec.expires - now
        if left * 3 < life && longer { return true }
        if let hostExpires, rec.expires < hostExpires, now >= rec.issuedAt + Self.reissueGap, longer { return true }
        return false
    }

    /// Whether an address issued to a host is due to be issued anew at `now` (its binding
    /// changed, it ended or nears its end), without regard to the host's own address.
    public func renewalDue(owner: P256.Signing.PublicKey, now: UInt64) -> Bool {
        if let (binding, body) = currentBinding(owner: owner, now: now),
           issued.values.contains(where: {
               Self.needsReissue($0, bindingSig: binding.sig, bindingExpires: body.expires, now: now)
           }) {
            return true
        }
        if let start = currentStartBinding(owner: owner, now: now), let body = try? start.decode(BindingBody.self),
           startIssued.values.contains(where: {
               Self.needsReissue($0, bindingSig: start.sig, bindingExpires: body.expires, now: now)
           }) {
            return true
        }
        return false
    }

    /// The shortest time between two addresses issued to follow the host's.
    static let reissueGap: UInt64 = 86_400

    /// The address for a host that it hasn't acknowledged, if it is still current.
    public func pending(for hostID: KeyID, owner: P256.Signing.PublicKey, now: UInt64) -> Issued? {
        guard let rec = issued[hostID.text], rec.pending, now < rec.expires,
              currentBinding(owner: owner, now: now)?.signed.sig == rec.bindingSig
        else { return nil }
        return rec
    }

    /// The host acknowledged generation `gen` of this device's address in `slot`. True if
    /// that changed anything. A generation never issued acknowledges nothing.
    public mutating func acknowledged(host hostID: KeyID, slot: String, gen: UInt64) -> Bool {
        if slot == Self.startSlot {
            guard var rec = startIssued[hostID.text], gen <= rec.gen, gen > rec.acked else { return false }
            rec.acked = gen
            startAddresses = startIssued.merging([hostID.text: rec]) { _, new in new }
            return true
        }
        guard slot == Self.app, var rec = issued[hostID.text], gen <= rec.gen, gen > rec.acked else { return false }
        rec.acked = gen
        issued[hostID.text] = rec
        return true
    }

    /// Forgets the address issued to a host that is no longer paired.
    public mutating func forget(host hostID: KeyID) {
        issued[hostID.text] = nil
        if startAddresses?[hostID.text] != nil { startAddresses?[hostID.text] = nil }
    }
}

extension CommandResult {
    /// The acknowledgements in a `push.addresses` result: `data.acks`, slot and generation.
    public var addressAcks: [(slot: String, gen: UInt64)] {
        guard case .object(let data)? = data, case .array(let acks)? = data["acks"] else { return [] }
        return acks.compactMap { ack in
            guard case .object(let o) = ack, case .string(let slot)? = o["slot"], case .integer(let gen)? = o["gen"],
                  gen >= 0
            else { return nil }
            return (slot, UInt64(gen))
        }
    }
}
