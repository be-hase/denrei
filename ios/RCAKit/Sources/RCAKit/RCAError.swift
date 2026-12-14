/// Errors of the crypto and framing layers. Messages never include key material.
public enum RCAError: Error, Equatable, Sendable {
    case malformed(String)
    case encoding(String)
    /// A signature or MAC check failed.
    case badSignature
    /// Decryption failed.
    case crypto
    case tooLarge
    /// A record arrived after a gap.
    case outOfOrder
    case unsupportedVersion(UInt8)
    /// The peer aborted the handshake with this reason.
    case aborted(String)
    /// The channel has carried its maximum number of records or bytes.
    case exhausted
}
