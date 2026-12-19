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
        }
    }
}
