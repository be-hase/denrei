import DenreiKit
import Foundation

// What an agent runs with: its model, effort and permission mode. The rules are the core's in Rust
// (`daemon/crates/denrei-app/src/settings.rs`).

private func ask<Answer: Decodable>(_ question: CoreCall) -> Answer? { SessionCore.ask(CoreCall("settings", with: question)) }

/// One of a picker's rows.
struct Pick: Hashable, Identifiable, Decodable {
    /// Nil: the default.
    let id: String?
    private let named: Said
    private let described: Said?

    var name: String { named.text }
    var about: String? { described?.text }

    private enum CodingKeys: String, CodingKey { case id, named = "name", described = "about" }

    init(id: String?, name: String) {
        self.id = id
        named = .plain(name)
        described = nil
    }
}

/// The permission modes the app offers, by agent: their names, what each does in a line, and
/// its symbol (docs/spec/07-ios-app.md#composer). `bypassPermissions` never is.
enum PermissionModes {
    static func pick(_ mode: String?, agent: Agent) -> Pick {
        ask(CoreCall("mode", ["agent": agent.rawValue, "mode": mode])) ?? Pick(id: mode, name: mode ?? "")
    }

    /// Those a running session can be switched to from `current`, in the order the Mac gave (`listed`;
    /// nil: not asked yet). `unsaid`: the Mac doesn't say which one the default is.
    static func offered(_ agent: Agent, listed: [String]?, current: String? = nil, unsaid: Bool = false) -> [Pick] {
        ask(CoreCall("modes", ["agent": agent.rawValue, "listed": listed, "current": current, "unsaid": unsaid])) ?? []
    }

    /// Its SF Symbol; nil is the default, as set up on the Mac.
    static func symbol(_ mode: String?, agent: Agent) -> String {
        switch (agent, mode) {
        case (_, nil): "gearshape"
        case (.codex, "auto"): "checkmark.shield"
        case (_, "manual"): "hand.raised"
        case (_, "acceptEdits"): "chevron.left.forwardslash.chevron.right"
        case (_, "plan"): "doc.text"
        case (_, "auto"): "bolt"
        case (_, "dontAsk"): "nosign"
        default: "questionmark.circle"
        }
    }
}

/// The model of a session and its effort, for the composer's button.
struct ModelLabel: Decodable {
    private let named: Said
    private let level: Said?

    var name: String { named.text }
    var effort: String? { level?.text }

    private enum CodingKeys: String, CodingKey { case named = "name", level = "effort" }

    /// `replying` and `running`: the model the last reply came from, and the effort, that it runs
    /// with. `atMac`: its conversation is open at the Mac, which has settings of its own.
    static func of(
        _ settings: LaunchSettings, replying: String?, running: String?, atMac: Bool, agent: Agent, catalog: [AgentModel]
    ) -> ModelLabel {
        ask(CoreCall("label", [
            "agent": agent.rawValue, "settings": settings, "replying": replying, "running": running, "at_mac": atMac,
            "catalog": catalog,
        ])) ?? ModelLabel(named: .plain(settings.model ?? ""), level: nil)
    }
}

/// The settings of a launch (docs/spec/07-ios-app.md#new-session) or of a launched
/// session (#session) as the form has them.
struct SettingsDraft: Equatable {
    /// The model picked: the agent's default, one offered, or one typed in.
    enum Model: Hashable {
        case standard
        case named(String)
        case other
    }

    let agent: Agent
    private(set) var model = Model.standard
    /// The model typed in, for `.other`.
    private(set) var typed = ""
    /// nil: the agent's default.
    var effort: String?
    /// The permission mode (Claude Code's, or Codex's approval mode); nil: the agent's default.
    var mode: String?
    /// The modes the Mac listed for the agent; nil: not asked yet.
    var listedModes: [String]?
    /// What a running session has now; nil for a launch.
    private(set) var current: LaunchSettings?
    /// ...and what it runs with, chosen or not.
    var runs = LaunchSettings()
    /// What the agent runs with when nothing is chosen; nil when the Mac hasn't said, or can't.
    private(set) var defaults: LaunchSettings?
    /// The Mac is still to say.
    private(set) var awaitsDefaults = false
    /// A past conversation goes on, in what it last ran with (`runs`, as far as it is known).
    private(set) var continues = false
    /// The models of the agent's catalog, as the Mac gave them (`use(_:)`).
    private(set) var catalog: [AgentModel] = []
    /// The model was picked or typed in here, not taken from the settings the form began with.
    private var edited = false

    init(agent: Agent, settings: LaunchSettings = LaunchSettings(), current: LaunchSettings? = nil,
         catalog: [AgentModel] = [], modes: [String]? = nil) {
        self.agent = agent
        listedModes = modes
        self.current = current
        self.catalog = catalog
        change("begin", settings)
    }

    private mutating func change(_ how: String, _ with: some CoreJSON) {
        guard let now: SettingsDraft = ask(CoreCall("changed", ["draft": self, "change": CoreCall(how, with: with)])) else { return }
        self = now
    }

    mutating func type(_ text: String) {
        if text != typed { change("type", text) }
    }

    /// Takes the catalog the Mac gave: a model the form began with (remembered, or the
    /// session's) that is one of its models is then picked by its name.
    mutating func use(_ catalog: [AgentModel]) {
        if catalog != self.catalog { change("use", catalog) }
    }

    /// Takes what `host` says the agent runs with in `path` when nothing is chosen.
    @MainActor mutating func use(defaultsOf host: HostConnection, path: String?) {
        defaults = host.defaults(agent, path: path)
        awaitsDefaults = host.awaitsDefaults(agent, path: path)
    }

    /// The model picked in the picker: an effort it doesn't take goes back to the default.
    mutating func pick(_ model: Model) { change("pick", model) }

    /// The running session's settings changed from `before` to `now` meanwhile, from another device,
    /// say: what wasn't changed here follows.
    mutating func follow(_ now: LaunchSettings, from before: LaunchSettings) {
        change("follow", CoreFields(["now": now, "before": before]))
    }

    /// What the pickers show of it, and what is sent.
    var shown: Shown {
        if let last = Self.last, last.draft == self { return last.shown }
        guard let shown: Shown = ask(CoreCall("shown", with: self)) else { return Shown() }
        Self.last = (self, shown)
        return shown
    }

    /// The screens ask for it several times in a row.
    private static var last: (draft: SettingsDraft, shown: Shown)?

    struct Shown {
        /// What is chosen, else what runs then; the default only when that isn't known.
        var model = Model.standard
        var effort: String?
        var mode: String?
        /// Those the agent recommends, and the earlier ones it lists apart.
        var models: [Pick] = []
        var older: [Pick] = []
        var efforts: [Pick] = []
        /// None but the default where the Mac lists none: then there is no picker of them.
        var modes: [Pick] = []
        /// Codex can't take the session back to its default model or effort, and the Mac doesn't
        /// say what they are.
        var noWayBack = false
        fileprivate var wrong: Said?
        /// What is sent; nil while it can't be.
        var settings: LaunchSettings?
        /// What of `settings` isn't the Mac's default.
        var own = LaunchSettings()
        /// What isn't changed here, and is the session's to keep: another device may change it as
        /// this is sent.
        var kept: Set<LaunchSettings.Name> = []
        /// Different from what the session has now (always for a launch).
        var changed = false
        fileprivate var parts: [Said] = []

        var hasModes: Bool { modes.contains { $0.id != nil } }
        /// What is wrong with the model typed in.
        var problem: String? { wrong?.text }
        /// One line for the settings, as the pickers show them.
        var summary: String { Said.joined(parts).text }
    }

    static func summary(_ settings: LaunchSettings, agent: Agent, catalog: [AgentModel] = []) -> String {
        let parts: [Said]? = ask(CoreCall("summary", ["settings": settings, "agent": agent.rawValue, "catalog": catalog]))
        return Said.joined(parts ?? []).text
    }
}

extension SettingsDraft: Decodable, CoreJSON {
    init(from decoder: any Decoder) throws {
        let o = try CoreObject(decoder)
        agent = Agent(rawValue: try o("agent"))
        model = try o("model")
        typed = try o("typed")
        effort = try o.some("effort")
        mode = try o.some("mode")
        listedModes = try o.some("listed_modes")
        current = try o.some("current")
        runs = try o("runs")
        defaults = try o.some("defaults")
        awaitsDefaults = try o.on("awaits_defaults")
        continues = try o.on("continues")
        catalog = try o.list("catalog")
        edited = try o.on("edited")
    }

    var inJSON: JSONValue {
        CoreFields([
            "agent": agent.rawValue, "model": model, "typed": typed, "effort": effort, "mode": mode, "listed_modes": listedModes,
            "current": current, "runs": runs, "defaults": defaults, "awaits_defaults": awaitsDefaults, "continues": continues,
            "catalog": catalog, "edited": edited,
        ]).inJSON
    }
}

extension SettingsDraft.Model: Decodable, CoreJSON {
    init(from decoder: any Decoder) throws {
        if let name = try? decoder.singleValueContainer().decode(String.self) {
            self = name == "other" ? .other : .standard
        } else {
            self = .named(try CoreObject(decoder)("named"))
        }
    }

    var inJSON: JSONValue {
        switch self {
        case .standard: .string("standard")
        case .named(let name): .object(["named": .string(name)])
        case .other: .string("other")
        }
    }
}

extension SettingsDraft.Shown: Decodable {
    init(from decoder: any Decoder) throws {
        let o = try CoreObject(decoder)
        model = try o("model")
        effort = try o.some("effort")
        mode = try o.some("mode")
        models = try o.list("models")
        older = try o.list("older")
        efforts = try o.list("efforts")
        modes = try o.list("modes")
        noWayBack = try o.on("no_way_back")
        wrong = try o.some("problem")
        settings = try o.some("settings")
        own = try o("own")
        let names: [String] = try o.list("kept")
        kept = Set(names.compactMap(LaunchSettings.Name.init(rawValue:)))
        changed = try o.on("changed")
        parts = try o.list("summary")
    }
}

extension LaunchSettings: CoreJSON {
    var inJSON: JSONValue { CoreFields(["model": model, "effort": effort, "mode": mode]).inJSON }

    /// What the agent runs with when nothing is chosen, from a `launch.defaults` result's `data`,
    /// without a value that isn't one. What the Mac can't tell is left out.
    static func said(_ data: JSONValue?) -> LaunchSettings {
        guard case .object(let fields)? = data, let defaults = fields["defaults"], case .object = defaults else { return LaunchSettings() }
        return ask(CoreCall("defaults", with: defaults)) ?? LaunchSettings()
    }
}

extension AgentModel: @retroactive Decodable, CoreJSON {
    public init(from decoder: any Decoder) throws {
        let o = try CoreObject(decoder)
        self.init(
            model: try o("model"), name: try o("name"), defaultEffort: try o.some("default_effort"), efforts: try o.list("efforts"),
            isDefault: try o.on("default"), isOlder: try o.on("older"))
    }

    var inJSON: JSONValue {
        CoreFields([
            "model": model, "name": name, "default_effort": defaultEffort, "efforts": efforts, "default": isDefault, "older": isOlder,
        ]).inJSON
    }
}

/// What the Mac takes for an agent, from a `launch.models` result's `data`.
struct AgentCatalog: Decodable {
    let models: [AgentModel]
    let modes: [String]

    static func said(_ data: JSONValue?, agent: Agent) -> AgentCatalog? {
        ask(CoreCall("catalog", ["agent": agent.rawValue, "data": resultData(data)]))
    }
}

// What the next New Session starts with

/// The agent last picked in New session, which the next one starts with, on any Mac.
enum LastAgent {
    private static let key = "newSessionAgent"

    /// Claude Code until one was picked, and for one New session doesn't offer.
    static func read(in defaults: UserDefaults = .standard) -> Agent {
        #if DEBUG
        // The screenshots start the same each time.
        if Demo.current != nil { return .claude }
        #endif
        return defaults.string(forKey: key) == Agent.codex.rawValue ? .codex : .claude
    }

    static func picked(_ agent: Agent, in defaults: UserDefaults = .standard) {
        defaults.set(agent.rawValue, forKey: key)
    }
}

/// The settings last launched with, for each agent: New session starts from them.
nonisolated extension LaunchSettings {
    static func key(agent: Agent) -> String { "launchSettings." + agent.rawValue }

    static func remembered(for agent: Agent, in defaults: UserDefaults = .standard) -> LaunchSettings {
        defaults.data(forKey: key(agent: agent)).flatMap { try? JSONDecoder().decode(LaunchSettings.self, from: $0) } ?? LaunchSettings()
    }

    static func remember(_ settings: LaunchSettings, for agent: Agent, in defaults: UserDefaults = .standard) {
        if !settings.isDefault, let data = try? JSONEncoder().encode(settings) {
            defaults.set(data, forKey: key(agent: agent))
        } else {
            defaults.removeObject(forKey: key(agent: agent))
        }
    }
}
