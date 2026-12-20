import Foundation
import Network

/// The compact `ice` object of the signaling messages: `{"u", "p", "fp", "c"}`
/// (docs/spec/05-protocol.md#signaling-messages). `denrei-rtc` produces this device's and checks
/// the host's again; it is parsed here so that a malformed one is dropped before it goes
/// anywhere, and so an offer that doesn't fit a relay request can lose candidates from the end.
public struct Ice: Sendable, Equatable {
    /// At most this many candidates.
    public static let maxCandidates = 8
    /// A candidate string is at most this many bytes.
    public static let maxCandidateLength = 128
    static let ufragLength = 4...32
    static let pwdLength = 22...64
    static let foundationLength = 1...32

    /// The ICE username fragment.
    public let ufrag: String
    /// The ICE password.
    public let pwd: String
    /// SHA-256 of the sender's DTLS certificate.
    public let fingerprint: Data
    /// The candidate strings, in the sender's order.
    public private(set) var candidates: [String]

    /// Checks every limit; throws `.malformed` for an `ice` that breaks one.
    public init(ufrag: String, pwd: String, fingerprint: Data, candidates: [String]) throws(DenreiError) {
        guard Self.iceChars(ufrag, Self.ufragLength) else { throw .malformed("ice ufrag") }
        guard Self.iceChars(pwd, Self.pwdLength) else { throw .malformed("ice password") }
        guard fingerprint.count == 32 else { throw .malformed("ice fingerprint") }
        guard candidates.count <= Self.maxCandidates else { throw .malformed("ice candidate count") }
        for c in candidates { _ = try IceCandidate(c) }
        self.ufrag = ufrag
        self.pwd = pwd
        self.fingerprint = fingerprint
        self.candidates = candidates
    }

    /// Parses an `ice` object's JSON.
    public init(json: Data) throws(DenreiError) {
        guard let object = try? JSONSerialization.jsonObject(with: json) else { throw .malformed("ice") }
        try self.init(object: object)
    }

    /// Parses an `ice` object as `JSONSerialization` reads it.
    public init(object: Any) throws(DenreiError) {
        guard let o = object as? [String: Any], let u = o["u"] as? String, let p = o["p"] as? String, let fp = o["fp"] as? String,
              let c = o["c"] as? [Any]
        else { throw .malformed("ice") }
        let strings = c.compactMap { $0 as? String }
        guard strings.count == c.count else { throw .malformed("ice") }
        guard let fingerprint = try? Base64URL.decode(fp) else { throw .malformed("ice fingerprint") }
        try self.init(ufrag: u, pwd: p, fingerprint: fingerprint, candidates: strings)
    }

    /// Parses an `ice` object as it arrives in a signaling message.
    public init(value: JSONValue) throws(DenreiError) {
        guard case .object(let o) = value, case .string(let u)? = o["u"], case .string(let p)? = o["p"],
              case .string(let fp)? = o["fp"], case .array(let c)? = o["c"]
        else { throw .malformed("ice") }
        var strings: [String] = []
        for item in c {
            guard case .string(let s) = item else { throw .malformed("ice") }
            strings.append(s)
        }
        guard let fingerprint = try? Base64URL.decode(fp) else { throw .malformed("ice fingerprint") }
        try self.init(ufrag: u, pwd: p, fingerprint: fingerprint, candidates: strings)
    }

    /// `A-Z`, `a-z`, `0-9`, `+` and `/`, `length` of them.
    static func iceChars(_ s: String, _ length: ClosedRange<Int>) -> Bool {
        length.contains(s.utf8.count) && s.utf8.allSatisfy { b in
            (b >= 0x41 && b <= 0x5A) || (b >= 0x61 && b <= 0x7A) || (b >= 0x30 && b <= 0x39) || b == 0x2B || b == 0x2F
        }
    }

    var jsonText: JSONText {
        .object([
            ("c", .array(candidates.map { .string($0) })),
            ("fp", .string(Base64URL.encode(fingerprint))),
            ("p", .string(pwd)),
            ("u", .string(ufrag)),
        ])
    }

    /// The JSON object, with its keys in order.
    public var json: Data { Data(jsonText.serialized.utf8) }

    /// Drops the last candidate that isn't the one kept for its address family: the
    /// server-reflexive one if the family has one, its first otherwise. False when only those
    /// are left (docs/spec/05-protocol.md#signaling-messages).
    public mutating func dropOne() -> Bool {
        let parsed = candidates.map { try? IceCandidate($0) }
        func kept(v6: Bool) -> Int? {
            let family = parsed.indices.filter { parsed[$0]?.isIPv6 == v6 }
            return family.first { parsed[$0]?.type == .srflx } ?? family.first
        }
        let keep = [kept(v6: false), kept(v6: true)]
        guard let i = candidates.indices.reversed().first(where: { !keep.contains($0) }) else { return false }
        candidates.remove(at: i)
        return true
    }
}

/// One candidate string: `"<foundation> <component> <priority> <ip> <port> <type>"`, UDP only.
public struct IceCandidate: Sendable, Equatable {
    public enum Kind: String, Sendable {
        case host
        case srflx
    }

    public let foundation: String
    public let priority: UInt32
    /// The address literal, as written.
    public let ip: String
    public let port: UInt16
    public let type: Kind
    /// The address's 4 or 16 bytes.
    let address: Data

    public init(_ s: String) throws(DenreiError) {
        let bad = DenreiError.malformed("ice candidate")
        guard s.utf8.count <= Ice.maxCandidateLength else { throw bad }
        let f = s.split(separator: " ", omittingEmptySubsequences: false).map(String.init)
        guard f.count == 6, Ice.iceChars(f[0], Ice.foundationLength), f[1] == "1",
              let priority = Self.decimal(f[2], 1...UInt64(UInt32.max)),
              let address = Self.address(f[3]),
              let port = Self.decimal(f[4], 1...65535),
              let type = Kind(rawValue: f[5])
        else { throw bad }
        foundation = f[0]
        self.priority = UInt32(priority)
        ip = f[3]
        self.address = address.rawValue
        self.port = UInt16(port)
        self.type = type
    }

    public var isIPv6: Bool { address.count == 16 }

    /// Whether this candidate's address may be signaled: global unicast.
    public var isSignaledClass: Bool { IceCandidate.isSignaled(address) }

    /// A plain address literal: no zone, no brackets, no shortened IPv4 forms.
    static func address(_ s: String) -> IPAddress? {
        if s.contains(":") {
            guard !s.contains("%"), let v6 = IPv6Address(s) else { return nil }
            return v6
        }
        let parts = s.split(separator: ".", omittingEmptySubsequences: false)
        // Four decimal octets, without leading zeros (which some parsers read as octal).
        guard parts.count == 4, parts.allSatisfy({ decimal(String($0), 0...255) != nil }) else { return nil }
        return IPv4Address(s)
    }

    /// A decimal without sign or leading zeros, in `range`.
    static func decimal(_ s: String, _ range: ClosedRange<UInt64>) -> UInt64? {
        guard !s.isEmpty, s.utf8.count <= 10, s.utf8.allSatisfy({ $0 >= 0x30 && $0 <= 0x39 }) else { return nil }
        if s.utf8.count > 1, s.hasPrefix("0") { return nil }
        guard let n = UInt64(s), range.contains(n) else { return nil }
        return n
    }

    /// Every block of the IANA IPv4 Special-Purpose Address Registry, and multicast
    /// (docs/spec/04-transport.md#ice).
    private static let specialV4: [(UInt32, Int)] = [
        (0x0000_0000, 8), (0x0A00_0000, 8), (0x6440_0000, 10), (0x7F00_0000, 8), (0xA9FE_0000, 16),
        (0xAC10_0000, 12), (0xC000_0000, 24), (0xC000_0200, 24), (0xC01F_C400, 24), (0xC034_C100, 24),
        (0xC058_6300, 24), (0xC0A8_0000, 16), (0xC0AF_3000, 24), (0xC612_0000, 15), (0xC633_6400, 24),
        (0xCB00_7100, 24), (0xE000_0000, 4), (0xF000_0000, 4), (0xFFFF_FFFF, 32),
    ]

    /// The special-purpose blocks inside global unicast (2000::/3), by their first 48 bits.
    private static let specialV6: [(UInt64, Int)] = [
        (0x2001_0000_0000, 23), (0x2001_0DB8_0000, 32), (0x2002_0000_0000, 16), (0x2620_004F_8000, 48),
        (0x3FFF_0000_0000, 20),
    ]

    /// Whether an address (4 or 16 bytes) is global unicast.
    static func isSignaled(_ address: Data) -> Bool {
        let bytes = [UInt8](address)
        if bytes.count == 4 {
            let a = bytes.reduce(UInt32(0)) { $0 << 8 | UInt32($1) }
            return !specialV4.contains { net, bits in a >> (32 - bits) == net >> (32 - bits) }
        }
        guard bytes.count == 16 else { return false }
        let top = bytes[0..<6].reduce(UInt64(0)) { $0 << 8 | UInt64($1) }
        // Global unicast is 2000::/3.
        guard top >> 45 == 0b001 else { return false }
        return !specialV6.contains { net, bits in top >> (48 - bits) == net >> (48 - bits) }
    }
}
