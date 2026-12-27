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

    /// All of them the agent's defaults.
    public var isDefault: Bool { model == nil && effort == nil && mode == nil }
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
}
