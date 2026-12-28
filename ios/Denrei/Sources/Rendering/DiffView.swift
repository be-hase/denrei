import DenreiKit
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

    /// One file's part of a diff of several (`/diff`): its path, and its hunks (the whole part
    /// when it has none, a binary file's say).
    struct File: Equatable, Identifiable {
        var path: String
        var diff: String
        var id: String { path }
    }

    /// A diff split by file, at each `diff --git` line (one part when there is none). The path
    /// is the new side's (`+++ b/…`), or the old one's for a deleted file.
    static func files(_ diff: String) -> [File] {
        var parts: [[String]] = []
        // Not `split`: to it, the end of a line of a file with CRLF line ends is another character.
        for line in diff.components(separatedBy: "\n") {
            if line.hasPrefix("diff --git ") || parts.isEmpty { parts.append([]) }
            parts[parts.count - 1].append(line)
        }
        return parts.compactMap { lines in
            let text = lines.joined(separator: "\n").trimmingCharacters(in: .newlines)
            guard !text.isEmpty else { return nil }
            func side(_ prefix: String) -> String? {
                guard let line = lines.first(where: { $0.hasPrefix(prefix) }) else { return nil }
                let path = line.dropFirst(prefix.count).split(separator: "\t").first.map(String.init) ?? ""
                if path == "/dev/null" { return nil }
                return path.hasPrefix("a/") || path.hasPrefix("b/") ? String(path.dropFirst(2)) : path
            }
            let git = lines.first.flatMap { $0.hasPrefix("diff --git ") ? $0.split(separator: " ").last.map { String($0.dropFirst(2)) } : nil }
            // The header lines say what the path says: the diff starts at its first hunk.
            let hunks = lines.firstIndex { $0.hasPrefix("@@") }.map { lines[$0...].joined(separator: "\n") }
            return File(path: side("+++ ") ?? side("--- ") ?? git ?? "",
                        diff: hunks?.trimmingCharacters(in: .newlines) ?? text)
        }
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

    @Environment(\.dynamicTypeSize) private var typeSize

    private static let collapsedLines = 30
    @ScaledMetric(relativeTo: .caption) private var numberWidth: CGFloat = 34
    @ScaledMetric(relativeTo: .caption) private var signWidth: CGFloat = 10

    /// Long lines wrap instead of scrolling.
    let wrap: Bool
    /// All of it at once, with no Show all.
    let whole: Bool

    /// `detail`: what a diff that stands for one not shown says, by code.
    init(_ diff: String, detail: JSONValue? = nil, wrap: Bool = false, whole: Bool = false) {
        lines = UnifiedDiff.parse(MacText.diff(diff, detail: detail))
        self.wrap = wrap
        self.whole = whole
    }

    var body: some View {
        let long = !whole && lines.count > Self.collapsedLines
        let shown = long && !expanded ? Array(lines.prefix(Self.collapsedLines)) : lines
        let rows = VStack(alignment: .leading, spacing: 0) {
            ForEach(Array(shown.enumerated()), id: \.offset) { _, line in
                row(line)
            }
        }
        VStack(alignment: .leading, spacing: 0) {
            if wrap {
                rows
            } else {
                ScrollView(.horizontal) { rows }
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
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            // At the largest text sizes, the width goes to the lines themselves.
            if !typeSize.isAccessibilitySize {
                Text(line.old.map(String.init) ?? "").frame(width: numberWidth, alignment: .trailing)
                Text(line.new.map(String.init) ?? "").frame(width: numberWidth, alignment: .trailing)
            }
            Text(prefix(line.kind)).frame(width: signWidth)
            Text(line.text).fixedSize(horizontal: !wrap, vertical: true)
            Spacer(minLength: 0)
        }
        .foregroundStyle(line.kind == .hunk || line.kind == .file ? .secondary : .primary)
        .padding(.vertical, 1)
        .padding(.trailing, 8)
        .background(background(line.kind))
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(spoken(line))
        .accessibilityValue(numbers(line))
    }

    /// Its line number, or both where the change moved it.
    private func numbers(_ line: DiffLine) -> String {
        if let old = line.old, let new = line.new, old != new {
            return String(localized: "Line \(new), before the change \(old)")
        }
        return (line.new ?? line.old).map { String(localized: "Line \($0)") } ?? ""
    }

    /// One element for VoiceOver: what happened to the line, then its text.
    private func spoken(_ line: DiffLine) -> String {
        switch line.kind {
        case .added: String(localized: "Added: \(line.text)")
        case .removed: String(localized: "Removed: \(line.text)")
        default: line.text
        }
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
        case .hunk: .accentColor.opacity(0.08)
        default: .clear
        }
    }
}
