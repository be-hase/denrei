import CryptoKit
import Foundation

/// The local path's Bonjour tags (docs/spec/04-transport.md#discovery).
///
/// The daemon registers `_denrei._tcp` under an instance name only a paired device (or the
/// holder of an open pairing ticket) can recognize. A tag says nothing more than "maybe this
/// host": anyone on the network can copy one, so only the handshake authenticates.
public enum LocalTags {
    public static let serviceType = "_denrei._tcp"

    /// The tag a paired host announces on `day` (days since 1970-01-01, UTC).
    public static func discovery(key: some DataProtocol, day: Int64) -> String {
        tag(key: key, Data("denrei-local/1".utf8) + Data(String(day).utf8))
    }

    /// The tag announced while the pairing ticket `ticket` is open.
    public static func pairing(ticket: some DataProtocol) -> String {
        tag(key: ticket, Data("denrei-local-pair/1".utf8))
    }

    /// Today's and yesterday's tags, so a host whose clock is a little behind is found too.
    public static func discovery(key: some DataProtocol, at date: Date = .now) -> [String] {
        let today = day(of: date)
        return [discovery(key: key, day: today), discovery(key: key, day: today - 1)]
    }

    /// Days since 1970-01-01 in UTC.
    public static func day(of date: Date) -> Int64 {
        Int64((date.timeIntervalSince1970 / 86_400).rounded(.down))
    }

    /// `base32(HMAC-SHA-256(key, message)[0..10])`: 16 lowercase characters.
    private static func tag(key: some DataProtocol, _ message: Data) -> String {
        let mac = HMAC<SHA256>.authenticationCode(for: message, using: SymmetricKey(data: Data(key)))
        return Base32.encode(Data(mac).prefix(10))
    }
}

/// The local path's framing (docs/spec/04-transport.md#framing): `u32 length (big-endian) ||
/// payload`.
public enum LocalFrame {
    /// The largest payload on any path. Records are at most 256 KiB plus their header.
    public static let maxPayload = 512 * 1024
    static let headerLength = 4

    public static func encode(_ payload: some DataProtocol) throws(DenreiError) -> Data {
        guard payload.count <= maxPayload else { throw .tooLarge }
        return withUnsafeBytes(of: UInt32(payload.count).bigEndian) { Data($0) } + Data(payload)
    }

    /// The payload length a header announces, checked against the limit.
    public static func length(header: some DataProtocol) throws(DenreiError) -> Int {
        guard header.count == headerLength else { throw .malformed("frame header") }
        let length = Int(header.reduce(UInt32(0)) { $0 << 8 | UInt32($1) })
        guard length <= maxPayload else { throw .tooLarge }
        return length
    }
}
