import DenreiKit
import Foundation

/// A text the core gives: as it is, or one of the app's own by its key, with what fills it. It is
/// kept as the core gave it, and put in the app's language when it is shown.
indirect enum Said: Hashable, Decodable {
    /// An agent's words, a tool's, or those of a Mac with a code the core doesn't know.
    case plain(String)
    /// By its key in the string catalogs, which is its English.
    case known(String, [Hole])
    /// Several, with a dot between each two.
    case joined([Said])
    /// A text, and below it what says more.
    case noted(Said, more: Said)

    enum Hole: Hashable {
        case text(Said)
        case number(Int)
    }

    init(from decoder: any Decoder) throws {
        if let text = try? decoder.singleValueContainer().decode(String.self) {
            self = .plain(text)
        } else if let o = try? CoreObject(decoder) {
            self = if let key: String = try o.some("key") {
                .known(key, try o.list("with"))
            } else {
                .noted(try o("text"), more: try o("more"))
            }
        } else {
            self = .joined(try decoder.singleValueContainer().decode([Said].self))
        }
    }

    /// In the app's language.
    var text: String {
        switch self {
        case .plain(let text): text
        case .known(let key, let holes): Self.translated(key, holes)
        case .joined(let texts): texts.map(\.text).joined(separator: " · ")
        case .noted(let text, let more): "\(text.text)\n(\(more.text))"
        }
    }

    private static func translated(_ key: String, _ holes: [Hole]) -> String {
        var value = String.LocalizationValue.StringInterpolation(literalCapacity: key.count, interpolationCount: holes.count)
        var rest = key[...]
        for hole in holes {
            let mark = switch hole {
            case .text: "%@"
            case .number: "%lld"
            }
            guard let at = rest.range(of: mark) else { break }
            value.appendLiteral(String(rest[..<at.lowerBound]))
            switch hole {
            case .text(let said): value.appendInterpolation(said.text)
            case .number(let number): value.appendInterpolation(number)
            }
            rest = rest[at.upperBound...]
        }
        value.appendLiteral(String(rest))
        return String(localized: String.LocalizationValue(stringInterpolation: value), bundle: bundle(of: key))
    }

    /// The app's catalog, or DenreiKit's: what the Mac's codes say is there.
    private static func bundle(of key: String) -> Bundle {
        if let known = bundles[key] { return known }
        let none = "\u{0}"
        let bundle = Bundle.main.localizedString(forKey: key, value: none, table: nil) == none ? MacText.bundle : .main
        bundles[key] = bundle
        return bundle
    }

    private static var bundles: [String: Bundle] = [:]
}

/// As the core gave it, for the core to keep.
extension Said: CoreJSON {
    var inJSON: JSONValue {
        switch self {
        case .plain(let text): .string(text)
        case .known(let key, let holes): CoreFields(["key": key, "with": holes.isEmpty ? nil : holes]).inJSON
        case .joined(let texts): texts.inJSON
        case .noted(let text, let more): CoreFields(["text": text, "more": more]).inJSON
        }
    }
}

extension Said.Hole: CoreJSON {
    var inJSON: JSONValue {
        switch self {
        case .text(let said): said.inJSON
        case .number(let number): number.inJSON
        }
    }
}

extension Said.Hole: Decodable {
    init(from decoder: any Decoder) throws {
        if let number = try? decoder.singleValueContainer().decode(Int.self) {
            self = .number(number)
        } else {
            self = .text(try Said(from: decoder))
        }
    }
}
