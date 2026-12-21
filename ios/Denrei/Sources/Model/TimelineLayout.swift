import DenreiKit
import Foundation

/// How a session's timeline is laid out on screen (docs/spec/07-ios-app.md#session): the
/// tool calls next to each other share one box, the same notice said again in a row shows
/// once with a count, and the tool calls of a turn that has ended fold into one line.
enum TimelineEntry: Identifiable {
    /// An instruction, a reply, or a notice with something to do.
    case item(TimelineItem)
    /// A notice, said `times` times in a row.
    case notice(TimelineItem, times: Int)
    /// Tool calls next to each other.
    case tools([TimelineItem])
    /// The tool calls of a turn that has ended, with the text between them.
    case folded(Fold)

    var id: String {
        switch self {
        case .item(let item), .notice(let item, _): item.id
        case .tools(let items): "tools-" + (items.first?.id ?? "")
        case .folded(let fold): fold.id
        }
    }

    /// A turn's tool calls, folded: what its line says.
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

        init(items: [TimelineItem]) {
            self.items = items
            id = "fold-" + (items.first?.id ?? "")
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
    }

    /// A turn with fewer tool calls isn't folded: its line would say no less than they do.
    static let foldFrom = 3

    /// The entries for `items`. `running`: the last turn hasn't ended, so its tool calls
    /// stay open.
    static func layout(_ items: [TimelineItem], running: Bool) -> [TimelineEntry] {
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
                out += group(turn)
            }
        }
        return out
    }

    /// The part of a turn that folds: from its first tool call to its last, when it has
    /// enough of them and nothing between them that has to stay in view (the reply, a
    /// warning).
    private static func foldable(_ turn: ArraySlice<TimelineItem>) -> ClosedRange<Int>? {
        let tools = turn.indices.filter { if case .tool = turn[$0].kind { true } else { false } }
        guard tools.count >= foldFrom, let first = tools.first, let last = tools.last else { return nil }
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
