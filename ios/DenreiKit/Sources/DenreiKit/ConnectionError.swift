import Foundation

/// Why a connection to the daemon could not be made, or why it ended.
public enum ConnectionError: Error, Equatable, Sendable, CustomStringConvertible {
    /// No candidate for the host showed up on the local network in time.
    case notFound
    /// There is no connection to send on.
    case notConnected
    /// The daemon closed the connection.
    case disconnected
    /// Nothing arrived in time; says what was awaited.
    case timeout(String)
    /// The network connection failed.
    case network(String)
    /// A handshake, record or frame check failed, or the daemon aborted the handshake.
    case channel(DenreiError)
    /// The peer did something the protocol doesn't allow at this point.
    case unexpected(String)
    /// The daemon answered the pairing request with a refusal.
    case pairingRefused(MacText)
    /// The pairing was cancelled at the Mac (or its window closed) before both sides
    /// confirmed the words.
    case pairingCancelled
    /// The Mac removed this device: its authenticated `unpaired` came first on the channel,
    /// for the enrollment named (`nil` when an internet attempt's `rtc.reject` said
    /// `revoked`, which names none).
    case unpaired(enrollment: Int64?)
    /// Closed by this side.
    case closed
    /// The Mac didn't answer the internet path's offer in time: the Mac app isn't running,
    /// the Mac is asleep or offline, or a push was delayed.
    case noAnswer
    /// The Mac answered, but the two networks couldn't connect directly; says what
    /// `denrei-rtc` saw.
    case noDirectPath(String)
    /// The push gateway refused the internet path's offer.
    case gateway(GatewayError)
    /// This app and denrei for Mac speak no protocol revision in common: `outdated` says which
    /// is too old (docs/spec/05-protocol.md#versions-and-compatibility).
    case outdated(Outdated)
    /// The daemon's `refused`, in place of `welcome`, for a reason this version doesn't know.
    case macRefused(MacText)

    /// Which side is too old for the other.
    public enum Outdated: Sendable, Equatable {
        /// denrei on this device.
        case app
        /// denrei for Mac, on the Mac of this name (`nil` when it isn't known yet).
        case mac(name: String?)
    }

    /// Which side is too old, when that is why the connection failed: from the Mac's own
    /// word on the channel, or from a handshake abort that says so (cleartext, so shown and
    /// never acted on).
    public var outdated: Outdated? {
        switch self {
        case .outdated(let side): side
        case .channel(.aborted(let why)): Self.outdated(abort: why)
        default: nil
        }
    }

    /// The Mac's own word on the channel that no other path or candidate can change: it removed
    /// this device, or one side is too old for the other. A cleartext abort never settles.
    var settles: Bool {
        switch self {
        case .unpaired, .outdated: true
        default: false
        }
    }

    /// The side a handshake abort names: the daemon refuses an `m1` of a version it doesn't
    /// speak with "handshake version N is newer than this Mac's denrei; update denrei for
    /// Mac" or "handshake version N is too old for this Mac; update denrei on the device".
    static func outdated(abort why: String) -> Outdated? {
        guard why.hasPrefix("handshake version ") else { return nil }
        if why.hasSuffix(" is newer than this Mac's denrei; update denrei for Mac") { return .mac(name: nil) }
        if why.hasSuffix(" is too old for this Mac; update denrei on the device") { return .app }
        return nil
    }

    /// The reason the peer gave for aborting the handshake, such as "this device is not
    /// paired". Cleartext and unauthenticated: anyone on the network could have sent it, so
    /// it is not proof that the host refused, and only a reason the Mac gives is shown
    /// (`refusalReason`).
    public var refusal: String? {
        if case .channel(.aborted(let why)) = self { why } else { nil }
    }

    /// Seconds to wait before trying again, when the push gateway said so.
    public var retryAfter: UInt64? {
        if case .gateway(let error) = self { error.retryAfter } else { nil }
    }

    public var description: String {
        switch self {
        case .notFound: "the Mac was not found on the local network"
        case .notConnected: "not connected to the Mac"
        case .disconnected: "the Mac closed the connection"
        case .timeout(let what): "timed out waiting for \(what)"
        case .network(let why): "network: \(why)"
        // The reason is cleartext, from anyone on the network: quoted, with any control
        // characters escaped.
        case .channel(.aborted(let why)): "the handshake was aborted, unauthenticated reason \(String(reflecting: why))"
        case .channel(.notResumed(let why)):
            "the Mac didn't go on with the channel on the new connection, unauthenticated reason \(String(reflecting: why))"
        case .channel(let error): "channel: \(error)"
        case .unexpected(let what): "unexpected: \(what)"
        case .pairingRefused(let why): "pairing failed: \(why.english)"
        case .pairingCancelled: "pairing was cancelled at the Mac"
        case .unpaired(let enrollment): "the Mac removed this device (enrollment \(enrollment.map(String.init) ?? "unnamed"))"
        case .closed: "closed"
        case .noAnswer: "the Mac didn't answer over the internet"
        case .noDirectPath(let detail): "this network can't connect directly to the Mac (\(detail))"
        case .gateway(.rateLimited(let after)): "the push gateway asks to wait \(after) s before reaching the Mac again"
        case .gateway(.unregistered): "the Mac's push address is no longer valid; it gives a new one when it is reached on the local network"
        case .gateway(let error): "the push to the Mac didn't go out: \(error)"
        case .outdated(.app): "denrei on this device is too old for the Mac"
        case .outdated(.mac): "denrei for Mac is too old for this device"
        case .macRefused(let why): "the Mac refused: \(why.english)"
        }
    }
}
