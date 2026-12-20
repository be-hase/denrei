import Foundation

/// A JSON value written compactly, with object keys in the order given (as `serde_json`
/// writes the Rust structs), so the bodies signed here read like the daemon's.
indirect enum JSONText: Sendable {
    case string(String)
    case int(Int64)
    case uint(UInt64)
    case bool(Bool)
    case object([(String, JSONText)])
    case array([JSONText])
    /// Any value; its object keys are written sorted.
    case value(JSONValue)

    var serialized: String {
        var out = ""
        write(to: &out)
        return out
    }

    func write(to out: inout String) {
        switch self {
        case .string(let s): Self.quote(s, into: &out)
        case .int(let n): out += String(n)
        case .uint(let n): out += String(n)
        case .bool(let b): out += b ? "true" : "false"
        case .object(let fields):
            out += "{"
            for (i, (key, value)) in fields.enumerated() {
                if i > 0 { out += "," }
                Self.quote(key, into: &out)
                out += ":"
                value.write(to: &out)
            }
            out += "}"
        case .array(let items):
            out += "["
            for (i, item) in items.enumerated() {
                if i > 0 { out += "," }
                item.write(to: &out)
            }
            out += "]"
        case .value(let v):
            switch v {
            case .null: out += "null"
            case .bool(let b): JSONText.bool(b).write(to: &out)
            case .integer(let n): JSONText.int(n).write(to: &out)
            case .number(let d): out += d.isFinite ? "\(d)" : "null"
            case .string(let s): JSONText.string(s).write(to: &out)
            case .array(let items): JSONText.array(items.map { .value($0) }).write(to: &out)
            case .object(let o): JSONText.object(o.keys.sorted().map { ($0, .value(o[$0]!)) }).write(to: &out)
            }
        }
    }

    private static func quote(_ s: String, into out: inout String) {
        out += "\""
        for scalar in s.unicodeScalars {
            switch scalar {
            case "\"": out += "\\\""
            case "\\": out += "\\\\"
            case "\n": out += "\\n"
            case "\r": out += "\\r"
            case "\t": out += "\\t"
            case "\u{08}": out += "\\b"
            case "\u{0C}": out += "\\f"
            case _ where scalar.value < 0x20:
                out += "\\u00" + String(format: "%02x", scalar.value)
            default:
                out.unicodeScalars.append(scalar)
            }
        }
        out += "\""
    }
}
