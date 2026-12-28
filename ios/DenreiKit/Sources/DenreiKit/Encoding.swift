import Foundation

/// Base64url without padding. Decoding is strict: no padding, no whitespace, and unused
/// trailing bits must be zero, so every value has exactly one encoding.
public enum Base64URL {
    private static let codec = RadixCodec(
        alphabet: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_", bits: 6)

    public static func encode(_ data: some DataProtocol) -> String {
        codec.encode([UInt8](data))
    }

    public static func decode(_ text: String) throws(DenreiError) -> Data {
        guard let bytes = codec.decode(Array(text.utf8)) else { throw .encoding("base64") }
        return Data(bytes)
    }
}

/// Lowercase base32 (RFC 4648 alphabet) without padding, as used for ids. Decoding accepts
/// either case and is otherwise strict.
public enum Base32 {
    private static let codec = RadixCodec(alphabet: "abcdefghijklmnopqrstuvwxyz234567", bits: 5)

    public static func encode(_ data: some DataProtocol) -> String {
        codec.encode([UInt8](data))
    }

    static func decode(_ text: String) -> Data? {
        let lower = text.utf8.map { (0x41...0x5a).contains($0) ? $0 | 0x20 : $0 }
        return codec.decode(lower).map { Data($0) }
    }
}

/// Encodes bytes `bits` at a time (5 or 6) with no padding.
private struct RadixCodec: Sendable {
    let symbols: [UInt8]
    let values: [UInt8: UInt32]
    let bits: Int

    init(alphabet: String, bits: Int) {
        symbols = Array(alphabet.utf8)
        values = Dictionary(uniqueKeysWithValues: symbols.enumerated().map { ($1, UInt32($0)) })
        self.bits = bits
    }

    func encode(_ bytes: [UInt8]) -> String {
        var out = [UInt8]()
        var acc: UInt32 = 0
        var n = 0
        let mask = UInt32(1 << bits) - 1
        for b in bytes {
            acc = acc << 8 | UInt32(b)
            n += 8
            while n >= bits {
                n -= bits
                out.append(symbols[Int(acc >> UInt32(n) & mask)])
            }
            acc &= UInt32(1 << n) - 1
        }
        if n > 0 {
            out.append(symbols[Int(acc << UInt32(bits - n) & mask)])
        }
        return String(decoding: out, as: UTF8.self)
    }

    func decode(_ chars: [UInt8]) -> [UInt8]? {
        // A final symbol must contribute at least one whole byte.
        guard chars.count * bits % 8 < bits else { return nil }
        var out = [UInt8]()
        var acc: UInt32 = 0
        var n = 0
        for c in chars {
            guard let v = values[c] else { return nil }
            acc = acc << UInt32(bits) | v
            n += bits
            if n >= 8 {
                n -= 8
                out.append(UInt8(acc >> UInt32(n) & 0xff))
                acc &= UInt32(1 << n) - 1
            }
        }
        // Unused trailing bits must be zero.
        return acc == 0 ? out : nil
    }
}
