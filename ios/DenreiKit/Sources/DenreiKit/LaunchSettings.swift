import Foundation

/// The settings a launched session runs with: the agent's model, effort and permission mode.
/// Each one left out is the agent's own default
/// (docs/spec/05-protocol.md#settings-of-a-launched-session).
public struct LaunchSettings: Sendable, Equatable, Hashable, Codable {
    public var model: String?
    public var effort: String?
    /// The permission mode, in Claude Code's names (Codex takes `manual`, `auto` and `plan`).
    public var mode: String?

    /// One of the settings.
    public enum Name: String, Sendable, Hashable { case model, effort, mode }

    public init(model: String? = nil, effort: String? = nil, mode: String? = nil) {
        self.model = model
        self.effort = effort
        self.mode = mode
    }

    /// From the `settings` object of a message; a field that isn't a string is left out.
    public init(json: JSONValue?) {
        guard case .object(let fields)? = json else { return }
        if case .string(let v)? = fields["model"] { model = v }
        if case .string(let v)? = fields["effort"] { effort = v }
        if case .string(let v)? = fields["mode"] { mode = v }
    }

    /// From a `launch.defaults` result's `data`: what the agent runs with when nothing is chosen.
    /// What the Mac can't tell is left out.
    public static func defaults(data: JSONValue?) -> LaunchSettings {
        guard case .object(let fields)? = data else { return LaunchSettings() }
        return LaunchSettings(checked: fields["defaults"])
    }

    /// As `init(json:)`, without a value that isn't one.
    init(checked json: JSONValue?) {
        self.init(json: json)
        model = model.flatMap { Self.validModel($0) ? $0 : nil }
        effort = effort.flatMap { Self.validEffort($0) ? $0 : nil }
        mode = mode.flatMap { Self.validMode($0) ? $0 : nil }
    }

    /// Whether `mode` is a name a permission mode may have: 1 to 32 ASCII letters.
    static func validMode(_ mode: String) -> Bool {
        !mode.isEmpty && mode.utf8.count <= 32
            && mode.unicodeScalars.allSatisfy { $0.isASCII && CharacterSet.letters.contains($0) }
    }

    /// All of them the agent's defaults.
    public var isDefault: Bool { model == nil && effort == nil && mode == nil }

    /// The longest model name the Mac takes.
    public static let maxModel = 64

    /// Whether `model` is one the Mac takes: 1 to 64 letters, digits and `.-_:[]`, not
    /// starting with `-`.
    public static func validModel(_ model: String) -> Bool {
        guard !model.isEmpty, model.utf8.count <= maxModel, !model.hasPrefix("-") else { return false }
        let allowed = Set("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.-_:[]".utf8)
        return model.utf8.allSatisfy(allowed.contains)
    }

    /// Whether `effort` is one the Mac takes from an agent's catalog: 1 to 32 lowercase
    /// letters, digits, `-` and `_`, not starting with `-`.
    public static func validEffort(_ effort: String) -> Bool {
        guard !effort.isEmpty, effort.utf8.count <= 32, !effort.hasPrefix("-") else { return false }
        let allowed = Set("abcdefghijklmnopqrstuvwxyz0123456789-_".utf8)
        return effort.utf8.allSatisfy(allowed.contains)
    }

    /// The effort levels offered for `agent` without a catalog entry for the model.
    public static func efforts(_ agent: Agent) -> [String] {
        agent == .claude ? ["low", "medium", "high", "xhigh", "max"] : ["minimal", "low", "medium", "high", "xhigh"]
    }

    /// The permission modes offered when the Mac doesn't list them (an older Mac): Claude
    /// Code's five, none for Codex. bypassPermissions never is.
    public static func modes(_ agent: Agent) -> [String] {
        agent == .claude ? ["manual", "acceptEdits", "plan", "auto", "dontAsk"] : []
    }

    /// The permission modes the agent takes, from a `launch.models` result's `data`
    /// (`permission_modes`), in its order; without the list (an older Mac), `modes(agent)`.
    /// bypassPermissions is never offered, nor a name that isn't 1 to 32 ASCII letters.
    public static func permissionModes(data: JSONValue?, agent: Agent) -> [String] {
        guard case .object(let fields)? = data, case .array(let list)? = fields["permission_modes"] else {
            return modes(agent)
        }
        var out: [String] = []
        for case .string(let m) in list
        where m != "bypassPermissions" && validMode(m) && !out.contains(m) {
            out.append(m)
        }
        return out
    }
}

/// A model of the agent's catalog, as `launch.models` gives it
/// (docs/spec/05-protocol.md#models): as the agent lists them on the Mac (or the Mac's own
/// list of Claude Code's), with the effort levels each takes.
public struct AgentModel: Sendable, Equatable, Hashable {
    /// What is sent as `model`.
    public var model: String
    /// Its name as shown.
    public var name: String
    /// The effort it runs with when none is chosen, one of `efforts`.
    public var defaultEffort: String?
    /// The effort levels it takes, in the catalog's order.
    public var efforts: [String]
    /// Whether the agent runs this model when none is chosen, as far as its catalog says
    /// (`default`). At most one model of a list has it.
    public var isDefault: Bool
    /// An earlier model, which the agent lists apart from those it recommends (`older`).
    public var isOlder: Bool

    public init(model: String, name: String, defaultEffort: String? = nil, efforts: [String] = [],
                isDefault: Bool = false, isOlder: Bool = false) {
        self.model = model
        self.name = name
        self.defaultEffort = defaultEffort
        self.efforts = efforts
        self.isDefault = isDefault
        self.isOlder = isOlder
    }

    /// From an entry of `data.models`: nil without a model name the Mac takes. Effort levels
    /// the Mac wouldn't take are left out, and a default that isn't among the others.
    public init?(json: JSONValue) {
        guard case .object(let fields) = json, case .string(let model)? = fields["model"],
              LaunchSettings.validModel(model) else { return nil }
        self.model = model
        if case .string(let name)? = fields["name"], !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            self.name = name
        } else {
            self.name = model
        }
        var efforts: [String] = []
        if case .array(let list)? = fields["efforts"] {
            for case .string(let e) in list where LaunchSettings.validEffort(e) && !efforts.contains(e) {
                efforts.append(e)
            }
        }
        self.efforts = efforts
        if case .string(let d)? = fields["default_effort"], efforts.contains(d) { defaultEffort = d }
        if case .bool(true)? = fields["default"] { isDefault = true } else { isDefault = false }
        if case .bool(true)? = fields["older"] { isOlder = true } else { isOlder = false }
    }

    /// The models of a `launch.models` result's `data`, in its order; an entry that can't be
    /// read, or names a model already listed, is skipped. Only the first model marked as the
    /// default keeps the mark.
    public static func list(data: JSONValue?) -> [AgentModel] {
        guard case .object(let fields)? = data, case .array(let entries)? = fields["models"] else { return [] }
        var out: [AgentModel] = []
        for entry in entries {
            guard var m = AgentModel(json: entry), !out.contains(where: { $0.model == m.model }) else { continue }
            if m.isDefault && out.contains(where: \.isDefault) { m.isDefault = false }
            out.append(m)
        }
        return out
    }

    /// The model of `models` the agent runs when none is chosen, if its catalog says.
    public static func defaultModel(in models: [AgentModel]) -> AgentModel? {
        models.first(where: \.isDefault)
    }

    /// The name of the model a reply came from (`SessionSummary.launchModel`): the agent may name
    /// it there without what the catalog's id has around it (`[1m]`, a cloud provider's prefix).
    public static func name(ofReplying id: String, in models: [AgentModel]) -> String {
        entry(ofReplying: id, in: models)?.name ?? claudeName(id) ?? id
    }

    /// The entry of `models` that the model a reply came from is.
    public static func entry(ofReplying id: String, in models: [AgentModel]) -> AgentModel? {
        func bare(_ id: String) -> Substring { id.prefix { $0 != "[" } }
        return models.first { $0.model == id }
            ?? models.first { bare($0.model) == bare(id) }
            ?? models.first { bare($0.model).hasSuffix("." + bare(id)) }
    }

    /// The name in a Claude model's id, for one the catalog doesn't have, or before it is read:
    /// "Opus 5.6" for `claude-opus-5-6`, whatever surrounds it (a provider's prefix, a date, `[1m]`).
    static func claudeName(_ id: String) -> String? {
        guard let match = id.firstMatch(of: /(?:^|\.)claude-([a-z]+)-(\d{1,2})(?:-(\d{1,2}))?(?=$|[-@:\[])/) else { return nil }
        let version = [match.2, match.3].compactMap { $0 }.joined(separator: ".")
        return "\(match.1.capitalized) \(version)"
    }
}
