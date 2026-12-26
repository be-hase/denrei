import DenreiKit
import Foundation

/// How a session's timeline is laid out on screen (docs/spec/07-ios-app.md#session): the
/// tool calls next to each other share one box, the same notice said again in a row shows
/// once with a count, the tool calls of a turn that has ended fold into one line, and so do
/// those next to each other in a turn that runs, but for the one that runs now.
enum TimelineEntry: Identifiable {
    /// An instruction, a reply, or a notice with something to do.
    case item(TimelineItem)
    /// A notice, said `times` times in a row.
    case notice(TimelineItem, times: Int)
    /// Tool calls next to each other.
    case tools([TimelineItem])
    /// The tool calls of a turn that ended with a reply, with the text between them; or finished ones
    /// next to each other.
    case folded(Fold)

    var id: String {
        switch self {
        case .item(let item), .notice(let item, _): item.id
        case .tools(let items): "tools-" + (items.first?.id ?? "")
        case .folded(let fold): fold.id
        }
    }

    /// The first item it shows: the same however the calls after it fold.
    var first: String {
        switch self {
        case .item(let item), .notice(let item, _): item.id
        case .tools(let items): items.first?.id ?? ""
        case .folded(let fold): fold.items.first?.id ?? ""
        }
    }

    /// Whether the item `id` is among those it shows.
    func holds(_ id: String) -> Bool {
        switch self {
        case .item(let item), .notice(let item, _): item.id == id
        case .tools(let items): items.contains { $0.id == id }
        case .folded(let fold): fold.items.contains { $0.id == id }
        }
    }

    /// Tool calls, folded: what their line says.
    struct Fold {
        var id: String
        var items: [TimelineItem]
        var tools: Int
        /// The files its edits changed.
        var files: Int
        var added: Int
        var removed: Int
        var failed: Int
        var denied: Int

        /// `run`: calls next to each other, rather than a turn's. Its line isn't the one its turn
        /// gets at its end, which starts closed.
        init(items: [TimelineItem], run: Bool = false) {
            self.items = items
            id = run ? Self.run(items.first) : "fold-" + (items.first?.id ?? "")
            var tools = 0, failed = 0, denied = 0, added = 0, removed = 0
            var files = Set<String>()
            for item in items {
                guard case .tool(let tool) = item.kind else { continue }
                tools += 1
                if tool.denied { denied += 1 } else if tool.ok == false { failed += 1 }
                if let diff = tool.diff {
                    let s = UnifiedDiff.stats(UnifiedDiff.parse(diff))
                    added += s.added
                    removed += s.removed
                    files.insert(tool.about)
                }
            }
            self.tools = tools
            self.failed = failed
            self.denied = denied
            self.added = added
            self.removed = removed
            self.files = files.count
        }

        /// The id of the fold of calls next to each other that starts with `first`.
        static func run(_ first: TimelineItem?) -> String { "run-" + (first?.id ?? "") }
    }

    /// Fewer tool calls aren't folded: their line would say no less than they do.
    static let foldFrom = 3

    /// The entries for `items`. `running`: the last turn hasn't ended, so the text between its
    /// tool calls stays in view. `open`: the tool calls whose details show, which don't fold
    /// away from under the reader while the turn runs; and the folds that are open, where they
    /// show anyway.
    static func layout(_ items: [TimelineItem], running: Bool, open opened: Set<String> = []) -> [TimelineEntry] {
        // A turn starts at each instruction.
        var turns: [ArraySlice<TimelineItem>] = []
        var start = items.startIndex
        for i in items.indices where i > start {
            if case .user = items[i].kind {
                turns.append(items[start..<i])
                start = i
            }
        }
        if start < items.endIndex { turns.append(items[start..<items.endIndex]) }
        var out: [TimelineEntry] = []
        for (n, turn) in turns.enumerated() {
            let open = running && n == turns.count - 1
            if !open, let span = foldable(turn) {
                out += group(turn[turn.startIndex..<span.lowerBound])
                out.append(.folded(Fold(items: Array(turn[span]))))
                out += group(turn[(span.upperBound + 1)..<turn.endIndex])
            } else {
                out += group(turn).flatMap { foldRun($0, open: opened) }
            }
        }
        return out
    }

    /// Tool calls next to each other, with those that have finished folded into one line when
    /// there are enough of them. From the first that still runs or is open, they stay as rows.
    private static func foldRun(_ entry: TimelineEntry, open: Set<String>) -> [TimelineEntry] {
        guard case .tools(let items) = entry else { return [entry] }
        let shown = open.contains(Fold.run(items.first))
        let done = items.prefix { item in
            guard case .tool(let tool) = item.kind else { return false }
            return (tool.ok != nil || tool.untold) && (shown || !open.contains(item.id))
        }
        guard done.count >= foldFrom else { return [entry] }
        let rest = Array(items[done.endIndex...])
        return [.folded(Fold(items: Array(done), run: true))] + (rest.isEmpty ? [] : [.tools(rest)])
    }

    /// The part of a turn that folds: from its first tool call to its last, when it has
    /// enough of them and nothing between them that has to stay in view (the reply, a
    /// warning). One with no final reply after them, as when it was stopped, has nothing that
    /// stands for them: it stays as it was while it ran.
    private static func foldable(_ turn: ArraySlice<TimelineItem>) -> ClosedRange<Int>? {
        let tools = turn.indices.filter { if case .tool = turn[$0].kind { true } else { false } }
        guard tools.count >= foldFrom, let first = tools.first, let last = tools.last else { return nil }
        guard turn[last...].contains(where: { if case .assistant(_, true) = $0.kind { true } else { false } }) else { return nil }
        for item in turn[first...last] {
            switch item.kind {
            case .tool, .assistant(_, false): continue
            case .notice(_, let level) where level == .info: continue
            default: return nil
            }
        }
        return first...last
    }

    /// Entries for rows that don't fold: tool calls next to each other in one, and the same
    /// notice in a row once.
    static func group(_ items: ArraySlice<TimelineItem>) -> [TimelineEntry] {
        var out: [TimelineEntry] = []
        for item in items {
            switch item.kind {
            case .tool:
                if case .tools(var tools)? = out.last {
                    tools.append(item)
                    out[out.count - 1] = .tools(tools)
                } else {
                    out.append(.tools([item]))
                }
            case let .notice(text, level):
                if case let .notice(last, times)? = out.last, case let .notice(lastText, lastLevel) = last.kind,
                   lastText == text, lastLevel == level {
                    out[out.count - 1] = .notice(last, times: times + 1)
                } else {
                    out.append(.notice(item, times: 1))
                }
            default:
                out.append(.item(item))
            }
        }
        return out
    }
}
