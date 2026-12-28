/// Errors of encodings and cryptography. Messages never include key material.
public enum DenreiError: Error, Equatable, Sendable {
    case malformed(String)
    case encoding(String)
    /// A signature check failed.
    case badSignature
    /// Encryption or decryption failed.
    case crypto
    case tooLarge
}
