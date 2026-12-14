import Foundation

/// Why a connection to the daemon could not be made, or why it ended.
public enum ConnectionError: Error, Equatable, Sendable, CustomStringConvertible {
    /// The relay closed the WebSocket: 4001 replaced, 4003 unauthorized or revoked,
    /// 4008 rate limit, 4009 kicked, 4010 timeout.
    case relayClosed(code: Int, reason: String)
    /// The relay reported an error: `unauthorized`, `host_offline`, `busy`, `bad_request`, `timeout`.
    case relay(code: String, message: String?)
    /// The daemon is not connected to the relay, or it disconnected.
    case hostOffline
    /// Nothing arrived in time; says what was awaited.
    case timeout(String)
    /// The network connection failed.
    case network(String)
    /// A handshake, record or frame check failed.
    case channel(RCAError)
    /// The peer did something the protocol doesn't allow at this point.
    case unexpected(String)
    /// The daemon answered the pairing request with a refusal.
    case pairingRefused(String)
    /// Closed by this side.
    case closed

    /// The relay refused this device: it is not (or no longer) in the host's device list.
    public var isUnauthorized: Bool {
        switch self {
        case .relayClosed(let code, _): code == 4003
        case .relay(let code, _): code == "unauthorized"
        default: false
        }
    }

    public var description: String {
        switch self {
        case .relayClosed(let code, let reason): "the relay closed the connection (\(code) \(reason))"
        case .relay(let code, let message): "relay: \(code)" + (message.map { " \($0)" } ?? "")
        case .hostOffline: "the daemon is not connected to the relay"
        case .timeout(let what): "timed out waiting for \(what)"
        case .network(let why): "network: \(why)"
        case .channel(let error): "channel: \(error)"
        case .unexpected(let what): "unexpected: \(what)"
        case .pairingRefused(let why): "pairing failed: \(why)"
        case .closed: "closed"
        }
    }

    /// Any error from this package's async APIs as a `ConnectionError`.
    init(_ error: any Error) {
        switch error {
        case let e as ConnectionError: self = e
        case let e as RCAError: self = .channel(e)
        case is CancellationError: self = .closed
        default: self = .unexpected(String(describing: error))
        }
    }
}
