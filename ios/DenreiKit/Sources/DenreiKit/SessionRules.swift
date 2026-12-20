import Foundation

/// What Allow for this session grants, for showing: Claude's permission suggestions
/// (docs/spec/05-protocol.md, `approval.requested`), one line each.
public enum SessionRules {
    /// What masking puts in place of a secret.
    static let masked = "[REDACTED]"

    public static func lines(_ rules: JSONValue?) -> [String] {
        guard case .array(let list)? = rules else { return [] }
        return list.flatMap { lines(suggestion: $0) ?? [$0.compactJSON] }
    }

    /// Whether every rule is of a kind and shape read exactly (none shown as raw JSON): a
    /// masked or unknown one isn't, and Allow for this session isn't offered next to it.
    public static func allKnown(_ rules: JSONValue?) -> Bool {
        guard let rules else { return true }
        guard case .array(let list) = rules else { return false }
        return list.allSatisfy { lines(suggestion: $0) != nil }
    }

    /// What one suggestion does; nil if it isn't known exactly (then it is shown as it is:
    /// a rule that isn't shown must not be granted unseen).
    private static func lines(suggestion: JSONValue) -> [String]? {
        // Only values known exactly: one masked in part (docs/spec/06-security.md#masking)
        // isn't, nor anything of a shape not read here.
        guard case .object(let o) = suggestion, !suggestion.containsText(SessionRules.masked) else { return nil }
        let behavior = o["behavior"].flatMap(\.text).flatMap { ["allow", "deny", "ask"].contains($0) ? $0 : nil }
        switch o["type"].flatMap(\.text) {
        case "addRules" where behavior == "allow":
            guard let rules = rules(o) else { return nil }
            return rules
        case "addRules":
            guard let rules = rules(o), let behavior else { return nil }
            return rules.map { rule in
                behavior == "deny"
                    ? String(localized: "Deny: \(rule)", bundle: .module) : String(localized: "Ask: \(rule)", bundle: .module)
            }
        case "replaceRules":
            guard let rules = rules(o), let behavior else { return nil }
            return rules.isEmpty
                ? [String(localized: "Removes every \(Self.name(behavior)) rule", bundle: .module)]
                : [String(localized: "Replaces every \(Self.name(behavior)) rule with: \(rules.joined(separator: ", "))", bundle: .module)]
        case "removeRules":
            guard let rules = rules(o), let behavior else { return nil }
            return rules.map { String(localized: "Removes the \(Self.name(behavior)) rule \($0)", bundle: .module) }
        case "addDirectories":
            guard let dirs = directories(o) else { return nil }
            return dirs.map { String(localized: "Access to \($0)", bundle: .module) }
        case "removeDirectories":
            guard let dirs = directories(o) else { return nil }
            return dirs.map { String(localized: "Removes the added directory \($0)", bundle: .module) }
        case "setMode":
            let modes = ["default", "acceptEdits", "plan", "bypassPermissions", "dontAsk"]
            guard let mode = o["mode"].flatMap(\.text), modes.contains(mode) else { return nil }
            // Claude Code's name of the mode, as it is there.
            return [String(localized: "Mode: \(mode)", bundle: .module)]
        default:
            return nil
        }
    }

    /// What a rule does, as it reads in a sentence.
    private static func name(_ behavior: String) -> String {
        switch behavior {
        case "allow": String(localized: "allow", bundle: .module)
        case "deny": String(localized: "deny", bundle: .module)
        default: String(localized: "ask", bundle: .module)
        }
    }

    /// `Tool(content)` for each rule; nil if any isn't one.
    private static func rules(_ o: [String: JSONValue]) -> [String]? {
        guard case .array(let list)? = o["rules"] else { return nil }
        var out: [String] = []
        for rule in list {
            guard case .object(let r) = rule, let tool = r["toolName"].flatMap(\.text), !tool.isEmpty else { return nil }
            switch r["ruleContent"] {
            case nil: out.append(tool)
            case .string(let content)?: out.append("\(tool)(\(content))")
            default: return nil
            }
        }
        return out
    }

    private static func directories(_ o: [String: JSONValue]) -> [String]? {
        guard case .array(let list)? = o["directories"] else { return nil }
        let dirs = list.compactMap(\.text)
        return dirs.count == list.count ? dirs : nil
    }
}

extension JSONValue {
    /// Indented, with sorted keys, for showing a tool's input.
    public var prettyJSON: String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return (try? encoder.encode(self)).flatMap { String(data: $0, encoding: .utf8) } ?? ""
    }

    /// Whether a string anywhere in it (keys included) contains `needle`.
    func containsText(_ needle: String) -> Bool {
        switch self {
        case .string(let s): s.contains(needle)
        case .array(let list): list.contains { $0.containsText(needle) }
        case .object(let o): o.contains { $0.key.contains(needle) || $0.value.containsText(needle) }
        default: false
        }
    }

    var text: String? {
        if case .string(let s) = self { return s }
        return nil
    }

    /// On one line, with sorted keys.
    public var compactJSON: String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        return (try? encoder.encode(self)).flatMap { String(data: $0, encoding: .utf8) } ?? ""
    }
}
