import SwiftUI

/// One line of a unified diff, with its line numbers on each side.
struct DiffLine: Equatable {
    enum Kind { case context, added, removed, hunk, file }
    var kind: Kind
    var text: String
    var old: Int?
    var new: Int?
}

enum UnifiedDiff {
    static func parse(_ diff: String) -> [DiffLine] {
        var out: [DiffLine] = []
        var old = 0
        var new = 0
        for raw in diff.components(separatedBy: "\n") {
            if raw.hasPrefix("@@") {
                // @@ -a,b +c,d @@
                let parts = raw.split(separator: " ")
                if parts.count >= 3 {
                    old = Int(parts[1].dropFirst().split(separator: ",").first ?? "") ?? 0
                    new = Int(parts[2].dropFirst().split(separator: ",").first ?? "") ?? 0
                }
                out.append(DiffLine(kind: .hunk, text: raw))
            } else if raw.hasPrefix("+++") || raw.hasPrefix("---") || raw.hasPrefix("diff ")
                || raw.hasPrefix("index ") {
                out.append(DiffLine(kind: .file, text: raw))
            } else if raw.hasPrefix("+") {
                out.append(DiffLine(kind: .added, text: String(raw.dropFirst()), new: new))
                new += 1
            } else if raw.hasPrefix("-") {
                out.append(DiffLine(kind: .removed, text: String(raw.dropFirst()), old: old))
                old += 1
            } else if raw.hasPrefix("\\") {
                out.append(DiffLine(kind: .file, text: raw))
            } else {
                let text = raw.hasPrefix(" ") ? String(raw.dropFirst()) : raw
                out.append(DiffLine(kind: .context, text: text, old: old, new: new))
                old += 1
                new += 1
            }
        }
        while let last = out.last, last.kind == .context, last.text.isEmpty { out.removeLast() }
        return out
    }

    /// Added and removed line counts.
    static func stats(_ lines: [DiffLine]) -> (added: Int, removed: Int) {
        (lines.count { $0.kind == .added }, lines.count { $0.kind == .removed })
    }
}

/// A unified diff with line numbers and colors. Long diffs are collapsed.
struct DiffView: View {
    let lines: [DiffLine]
    @State private var expanded = false

    private static let collapsedLines = 30

    init(_ diff: String) {
        lines = UnifiedDiff.parse(diff)
    }

    var body: some View {
        let long = lines.count > Self.collapsedLines
        let shown = long && !expanded ? Array(lines.prefix(Self.collapsedLines)) : lines
        VStack(alignment: .leading, spacing: 0) {
            ScrollView(.horizontal) {
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(Array(shown.enumerated()), id: \.offset) { _, line in
                        row(line)
                    }
                }
            }
            if long {
                Button(expanded ? "Show less" : "Show all \(lines.count) lines") {
                    expanded.toggle()
                }
                .font(.caption)
                .padding(8)
            }
        }
        .font(.system(.caption, design: .monospaced))
        .background(.fill.quaternary, in: RoundedRectangle(cornerRadius: 8))
        .clipShape(RoundedRectangle(cornerRadius: 8))
    }

    @ViewBuilder
    private func row(_ line: DiffLine) -> some View {
        HStack(spacing: 6) {
            Text(line.old.map(String.init) ?? "").frame(width: 34, alignment: .trailing)
            Text(line.new.map(String.init) ?? "").frame(width: 34, alignment: .trailing)
            Text(prefix(line.kind)).frame(width: 10)
            Text(line.text).fixedSize()
            Spacer(minLength: 0)
        }
        .foregroundStyle(line.kind == .hunk || line.kind == .file ? .secondary : .primary)
        .padding(.vertical, 1)
        .padding(.trailing, 8)
        .background(background(line.kind))
    }

    private func prefix(_ kind: DiffLine.Kind) -> String {
        switch kind {
        case .added: "+"
        case .removed: "−"
        default: ""
        }
    }

    private func background(_ kind: DiffLine.Kind) -> Color {
        switch kind {
        case .added: .green.opacity(0.15)
        case .removed: .red.opacity(0.15)
        case .hunk: .blue.opacity(0.08)
        default: .clear
        }
    }
}
