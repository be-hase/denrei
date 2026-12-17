/// Errors of the crypto and framing layers. Messages never include key material.
public enum DenreiError: Error, Equatable, Sendable {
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
    /// The peer answered R3 of a resumption with an abort and this reason: the transport
    /// doesn't carry the channel, which is kept, to resume on another.
    case notResumed(String)
    /// The channel has carried its maximum number of records or bytes.
    case exhausted
    /// The records kept for the peer fill the window: an application message waits for
    /// acknowledgements, and an ack-only record past the allowance closes the transport.
    case stalled
    /// A resumption asked for records never sent: the channel can't go on.
    case resumePoint
}
