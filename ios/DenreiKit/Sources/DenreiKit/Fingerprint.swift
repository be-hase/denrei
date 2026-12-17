import Foundation

/// The six words compared on the Mac and the phone during pairing.
public enum Fingerprint {
    /// Six words from `SHA-256("denrei-fingerprint/1" || th3)`, one per byte.
    public static func words(th3: Data) -> [String] {
        sha256(Data("denrei-fingerprint/1".utf8), th3).prefix(6).map { fingerprintWords[Int($0)] }
    }
}
