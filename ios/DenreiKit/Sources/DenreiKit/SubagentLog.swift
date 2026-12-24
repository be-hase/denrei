import Foundation

/// What a subagent was told, did and said, as far as this device has it: read page by page from
/// the Mac (`task.log`, docs/spec/05-protocol.md#background-tasks).
public struct SubagentLog: Sendable, Equatable {
    public struct Item: Sendable, Equatable, Identifiable {
        public enum Content: Sendable, Equatable {
            case prompt(String)
            /// Markdown.
            case text(String)
            case tool(Tool)
        }

        public var id: String
        public var at: Date?
        public var content: Content

        public init(id: String, at: Date? = nil, content: Content) {
            self.id = id
            self.at = at
            self.content = content
        }
    }

    public struct Tool: Sendable, Equatable {
        public var name: String
        public var summary: String
        public var input: JSONValue
        public var diff: String?
        /// What a diff that stands for one not shown says, by code.
        public var diffDetail: JSONValue?
        /// nil while it runs, and when how it went isn't known.
        public var ok: Bool?
        public var excerpt: String?
        /// It still runs.
        public var open: Bool

        public init(
            name: String, summary: String = "", input: JSONValue = .null, diff: String? = nil, diffDetail: JSONValue? = nil,
            ok: Bool? = nil, excerpt: String? = nil, open: Bool = false
        ) {
            self.name = name
            self.summary = summary
            self.input = input
            self.diff = diff
            self.diffDetail = diffDetail
            self.ok = ok
            self.excerpt = excerpt
            self.open = open
        }
    }

    /// Which part the Mac is asked for.
    public enum Asked: Sendable, Equatable {
        /// The latest, or only what comes after an item.
        case latest(after: String?)
        /// What comes right before an item.
        case before(String)
    }

    /// The Mac's answer.
    public struct Page: Sendable, Equatable {
        public var items: [Item]
        public var earlier: Bool
        /// What was asked for has more than fits: what the device has is replaced.
        public var gap: Bool
        public var state: SessionTask.State

        public init(items: [Item], earlier: Bool = false, gap: Bool = false, state: SessionTask.State = .running) {
            self.items = items
            self.earlier = earlier
            self.gap = gap
            self.state = state
        }
    }

    public private(set) var items: [Item] = []
    /// There is more before the first item, as the Mac says.
    private var more = false
    /// There is more before the first item, and room for it.
    public var earlier: Bool { more && items.count < Self.most }

    /// The most that is kept: the latest.
    static let most = 1000

    public init() {}

    /// What to ask for to go on: from the first item that may still change.
    public var next: Asked {
        let open = items.firstIndex { if case .tool(let tool) = $0.content { tool.open } else { false } }
        let known = items[..<(open ?? items.endIndex)]
        return .latest(after: known.last?.id)
    }

    /// Takes in the answer to `asked`.
    public mutating func take(_ page: Page, asked: Asked) {
        let known: ArraySlice<Item>
        switch asked {
        case .latest(let after?) where !page.gap:
            // Asked for before the items were replaced: past.
            guard let last = items.firstIndex(where: { $0.id == after }) else { return }
            known = items[...last]
        case .latest:
            // Earlier pages stay where the latest one goes on from them.
            if !page.gap, let first = page.items.first, let same = items.firstIndex(where: { $0.id == first.id }) {
                known = items[..<same]
            } else {
                known = []
                more = page.earlier
            }
        case .before(let first):
            guard items.first?.id == first else { return }
            items = (page.items + items).suffix(Self.most)
            more = page.earlier
            return
        }
        // One that comes in another place by now is there once.
        let new = Set(page.items.map(\.id))
        items = (known.filter { !new.contains($0.id) } + page.items).suffix(Self.most)
    }
}

extension SubagentLog.Page {
    /// From a result's `data`. An item of a kind this version doesn't know is left out.
    public init?(data: JSONValue?) {
        guard case .object(let fields)? = data, case .array(let entries)? = fields["items"] else { return nil }
        var state = SessionTask.State.ended
        if case .string(let s)? = fields["state"] { state = SessionTask.State(rawValue: s) ?? .ended }
        self.init(items: entries.compactMap(SubagentLog.Item.init), earlier: fields["earlier"] == .bool(true),
                  gap: fields["gap"] == .bool(true), state: state)
    }
}

extension SubagentLog.Item {
    init?(_ value: JSONValue) {
        guard case .object(let f) = value else { return nil }
        func s(_ key: String) -> String? { if case .string(let s)? = f[key] { s } else { nil } }
        guard let id = s("id") else { return nil }
        let content: Content
        switch s("kind") {
        case "prompt": content = .prompt(s("text") ?? "")
        case "text": content = .text(s("text") ?? "")
        case "tool":
            var ok: Bool?
            if case .bool(let b)? = f["ok"] { ok = b }
            content = .tool(SubagentLog.Tool(
                name: s("name") ?? "", summary: s("summary") ?? "", input: f["input"] ?? .null, diff: s("diff"),
                diffDetail: f["diff_detail"], ok: ok, excerpt: s("excerpt"), open: f["open"] == .bool(true)))
        default: return nil
        }
        var at: Date?
        if case .integer(let ms)? = f["at"] { at = Date(timeIntervalSince1970: Double(ms) / 1000) }
        self.init(id: id, at: at, content: content)
    }
}
