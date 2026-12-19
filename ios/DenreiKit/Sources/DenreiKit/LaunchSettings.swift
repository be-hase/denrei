import Foundation

/// The settings a launched session runs with: the agent's model, effort and, for Claude Code,
/// its permission mode. Each one left out is the agent's own default
/// (docs/spec/05-protocol.md#settings-of-a-launched-session).
public struct LaunchSettings: Sendable, Equatable, Hashable, Codable {
    public var model: String?
    public var effort: String?
    /// Claude Code's permission mode.
    public var mode: String?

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

    /// The longest model name the Mac takes.
    public static let maxModel = 64

    /// Whether `model` is one the Mac takes: 1 to 64 letters, digits and `.-_:[]`, not
    /// starting with `-`.
    public static func validModel(_ model: String) -> Bool {
        guard !model.isEmpty, model.utf8.count <= maxModel, !model.hasPrefix("-") else { return false }
        let allowed = Set("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.-_:[]".utf8)
        return model.utf8.allSatisfy(allowed.contains)
    }

    /// The model names offered for `agent`, besides Default and one typed in.
    public static func models(_ agent: Agent) -> [String] {
        agent == .claude ? ["fable", "opus", "sonnet", "haiku"] : []
    }

    /// The effort levels offered for `agent`.
    public static func efforts(_ agent: Agent) -> [String] {
        agent == .claude ? ["low", "medium", "high", "xhigh", "max"] : ["minimal", "low", "medium", "high", "xhigh"]
    }

    /// The permission modes offered (Claude Code only). bypassPermissions never is.
    public static func modes(_ agent: Agent) -> [String] {
        agent == .claude ? ["manual", "acceptEdits", "auto", "plan", "dontAsk"] : []
    }
}
