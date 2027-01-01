import SwiftUI
import UIKit

/// Renders Markdown natively: blocks laid out by `MarkdownParser`, inline styles from
/// `AttributedString`.
struct MarkdownView: View {
    let blocks: [MarkdownBlock]
    var secondary = false
    /// Whether it is what an item of a list says.
    var inItem = false

    init(_ markdown: String, secondary: Bool = false) {
        self.blocks = MarkdownParser.parse(markdown)
        self.secondary = secondary
    }

    init(blocks: [MarkdownBlock], secondary: Bool = false, inItem: Bool = false) {
        self.blocks = blocks
        self.secondary = secondary
        self.inItem = inItem
    }

    var body: some View {
        let pieces = MarkdownBlock.pieces(blocks)
        VStack(alignment: .leading, spacing: 0) {
            ForEach(Array(pieces.enumerated()), id: \.offset) { n, piece in
                Group {
                    if piece[0].isText {
                        ProseView(blocks: piece, secondary: secondary)
                    } else {
                        BlockView(block: piece[0], secondary: secondary)
                    }
                }
                .padding(.top, n == 0 ? 0 : TextStyles.space(from: pieces[n - 1].last!, to: piece[0], inItem: inItem))
            }
        }
        .lineSpacing(TextStyles.lineSpacing)
        .foregroundStyle(secondary ? .secondary : .primary)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Inline Markdown as an attributed string; plain text when it doesn't parse. Code stands out by a
/// tint behind it, and by `code`, a little smaller than the text, as its letters are wide. A link to
/// a file on the Mac, which a device can't open, is shown as the file's name.
func inlineMarkdown(_ text: String, code: Font = .callout.monospaced()) -> AttributedString {
    var out = parsedInline(text)
    let tint = Color.primary.opacity(0.12)
    for run in out.runs.reversed() {
        if run.inlinePresentationIntent?.contains(.code) == true {
            out[run.range].font = code
            out[run.range].backgroundColor = tint
        } else if case let words = String(out[run.range].characters), words.contains("<br") {
            // Agents break the lines of a table's cell with it.
            out.replaceSubrange(run.range, with: AttributedString(words.replacing(/<br ?\/?>/, with: "\n"), attributes: run.attributes))
        }
    }
    // Each link whole, however its words are written.
    for (link, range) in out.runs[\.link].reversed() {
        guard let link else { continue }
        guard let line = fileLine(link) else {
            if !link.opensOutside { out[range].link = nil }
            continue
        }
        out[range].link = nil
        out[range].font = code
        out[range].backgroundColor = tint
        if let line, !String(out[range].characters).contains(":\(line)") {
            var number = AttributedString(":\(line)")
            number.font = code
            number.backgroundColor = tint
            out.insert(number, at: range.upperBound)
        }
    }
    return out
}

extension URL {
    /// A link of a reply or a page may open it: on the web, or a mail to write. Another kind could
    /// make a call, or start something in an app.
    var opensOutside: Bool { ["http", "https", "mailto"].contains(scheme?.lowercased()) }
}

/// The line `link` names in a file on the Mac (`nil` within: none); `nil` for a link that says
/// where it is on the web, or a place on its own page.
func fileLine(_ link: URL) -> String?? {
    guard link.scheme == nil || link.isFileURL, link.host() == nil, !link.path().isEmpty else { return nil }
    if let fragment = link.fragment(), fragment.hasPrefix("L"), fragment.dropFirst().first?.isNumber == true {
        return .some(String(fragment.dropFirst().prefix { $0.isNumber }))
    }
    let parts = link.path().split(separator: ":").dropFirst()
    return .some(parts.first.flatMap { $0.allSatisfy(\.isNumber) ? String($0) : nil })
}

private func parsedInline(_ text: String) -> AttributedString {
    let options = AttributedString.MarkdownParsingOptions(
        interpretedSyntax: .inlineOnlyPreservingWhitespace,
        failurePolicy: .returnPartiallyParsedIfPossible
    )
    return (try? AttributedString(markdown: text, options: options)) ?? AttributedString(text)
}

/// Blocks of nothing but text.
private struct ProseView: View {
    let blocks: [MarkdownBlock]
    let secondary: Bool
    @Environment(\.dynamicTypeSize) private var size

    var body: some View {
        let styles = TextStyles(size: size)
        let heading: Int? = if case let .heading(level, _) = blocks[0] { level } else { nil }
        let baseline = (heading.map { styles.heading($0) } ?? styles.font(.body)).ascender
        SelectableText(content: .blocks(blocks, secondary: secondary))
            // A list's mark beside it is on its first line.
            .alignmentGuide(.firstTextBaseline) { _ in baseline }
    }
}

/// A block that is more than text (`MarkdownBlock.isText`).
private struct BlockView: View {
    let block: MarkdownBlock
    var secondary = false
    @Environment(\.dynamicTypeSize) private var size

    var body: some View {
        switch block {
        case .heading, .paragraph:
            ProseView(blocks: [block], secondary: secondary)
        case let .code(language, text):
            CodeBlockView(language: language, code: text, highlighted: true)
        case let .list(ordered, start, items):
            VStack(alignment: .leading, spacing: TextStyles.itemSpacing) {
                ForEach(Array(items.enumerated()), id: \.offset) { index, item in
                    HStack(alignment: .firstTextBaseline, spacing: TextStyles.afterMark) {
                        if let checked = item.checked {
                            Image(systemName: checked ? "checkmark.square" : "square")
                                .foregroundStyle(.secondary)
                                .accessibilityLabel(checked ? "Done" : "To do")
                        } else {
                            let mark = TextStyles(size: size).mark(index, ordered: ordered, start: start)
                            Text(AttributedString(mark))
                        }
                        MarkdownView(blocks: item.blocks, secondary: secondary, inItem: true)
                    }
                }
            }
            .padding(.leading, TextStyles.beforeMark)
        case let .quote(inner):
            HStack(spacing: 8) {
                RoundedRectangle(cornerRadius: 1.5).fill(.quaternary).frame(width: 3)
                MarkdownView(blocks: inner, secondary: true)
            }
        case let .table(header, rows, sides):
            TableBlockView(header: header, rows: rows, sides: sides)
        case .rule:
            Divider()
        }
    }
}

struct CodeBlockView: View {
    let language: String?
    let code: String
    /// Colored by its language, not a tool's input or output.
    var highlighted = false
    @State private var expanded = false
    @State private var colored: (block: CodeColors.Block, text: AttributedString)?
    @Environment(\.colorScheme) private var scheme

    private static let collapsedLines = 30

    /// A diff with the lines it adds and removes in their colors.
    static func diff(_ code: String) -> AttributedString {
        var out = AttributedString()
        let lines = code.components(separatedBy: "\n")
        for (n, text) in lines.enumerated() {
            var line = AttributedString((n == 0 ? "" : "\n") + text)
            // The names of the file before and after aren't lines of it.
            let names = text.hasPrefix("--- ") && n + 1 < lines.count && lines[n + 1].hasPrefix("+++ ")
                || text.hasPrefix("+++ ") && n > 0 && lines[n - 1].hasPrefix("--- ")
            if text.first == "+", !names { line.foregroundColor = .goodText }
            if text.first == "-", !names { line.foregroundColor = .badText }
            out += line
        }
        return out
    }

    var body: some View {
        let lines = code.components(separatedBy: "\n")
        let long = lines.count > Self.collapsedLines
        let shown = long && !expanded
            ? lines.prefix(Self.collapsedLines).joined(separator: "\n") : code
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                (language.map(Text.init(verbatim:)) ?? Text("Code")).font(.caption2).foregroundStyle(.secondary)
                Spacer()
                Button {
                    UIPasteboard.general.string = code
                } label: {
                    Image(systemName: "doc.on.doc").font(.caption).iconButtonSize()
                }
                .buttonStyle(.borderless)
                // Larger to touch than the line it is on.
                .padding(.vertical, -10)
                .padding(.trailing, -10)
                .accessibilityLabel("Copy code")
            }
            .padding(.horizontal, 10)
            .padding(.top, 6)
            ScrollView(.horizontal) {
                SelectableText(content: .code(text(shown)))
                    .fixedSize(horizontal: true, vertical: true)
                    .padding(10)
            }
            if long {
                Button(expanded ? "Show less" : "Show all \(lines.count) lines") {
                    expanded.toggle()
                }
                .font(.caption)
                .padding([.horizontal, .bottom], 10)
            }
        }
        .background(.fill.tertiary, in: RoundedRectangle(cornerRadius: 8))
        .task(id: block(shown)) {
            guard let block = block(shown) else { return }
            colored = await CodeColors.shared.color(block).map { (block, $0) }
        }
    }

    private var isDiff: Bool { ["diff", "patch"].contains(language?.lowercased()) }

    /// What is to be colored, if it is.
    private func block(_ shown: String) -> CodeColors.Block? {
        guard highlighted, !isDiff, let language else { return nil }
        return .init(code: shown, language: language, dark: scheme == .dark)
    }

    private func text(_ shown: String) -> AttributedString {
        if highlighted, isDiff { return Self.diff(shown) }
        guard let block = block(shown) else { return AttributedString(shown) }
        if let known = CodeColors.shared.known(block) { return known }
        // (before it was expanded, or in the other appearance)
        guard let colored, colored.block == block else { return AttributedString(shown) }
        return colored.text
    }
}

private struct TableBlockView: View {
    let header: [String]
    let rows: [[String]]
    let sides: [MarkdownBlock.Side]

    var body: some View {
        // On the screen's width with its cells wrapped; with too many columns for that, scrolled
        // sideways.
        ViewThatFits(in: .horizontal) {
            table(widest: nil)
            ScrollView(.horizontal) { table(widest: TableLayout.widestScrolled) }
        }
        .font(.callout)
        .lineSpacing(3)
        .background(.fill.quaternary, in: RoundedRectangle(cornerRadius: 10))
    }

    private func table(widest: CGFloat?) -> some View {
        TableLayout(columns: header.count, sides: sides, widest: widest) {
            ForEach(Array(header.enumerated()), id: \.offset) { column, cell in
                text(cell, column).bold().foregroundStyle(.secondary)
            }
            ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                Divider().layoutValue(key: TableLayout.Line.self, value: true)
                ForEach(Array(row.enumerated()), id: \.offset) { column, cell in
                    text(cell, column).textSelection(.enabled)
                }
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 4)
    }

    private func text(_ cell: String, _ column: Int) -> some View {
        Text(inlineMarkdown(cell, code: .subheadline.monospaced()))
            .multilineTextAlignment(sides[column] == .leading ? .leading : sides[column] == .center ? .center : .trailing)
    }
}

/// A table's cells in columns, each row as tall as its tallest cell, with a line between the rows.
struct TableLayout: Layout {
    /// The line above a row; the other subviews are its cells, left to right.
    struct Line: LayoutValueKey { static let defaultValue = false }

    /// No column is made narrower than this to fit, unless what it says is.
    static let narrowest: CGFloat = 84
    /// Scrolled sideways, no column is wider than this.
    static let widestScrolled: CGFloat = 220
    static let gap: CGFloat = 14
    static let padding: CGFloat = 9

    let columns: Int
    let sides: [MarkdownBlock.Side]
    /// The widest a column gets where the table isn't fitted to a width (`nil`: it is).
    let widest: CGFloat?

    /// The columns' widths in `available`: as wide as they would be, or the wide ones evenly
    /// narrower until all fit.
    static func widths(_ ideal: [CGFloat], in available: CGFloat) -> [CGFloat] {
        var widths = ideal
        var left = available
        // From the narrowest: each gets what it needs, up to an even share of what is left.
        for (n, column) in ideal.indices.sorted(by: { ideal[$0] < ideal[$1] }).enumerated() {
            widths[column] = min(ideal[column], max(0, left / CGFloat(ideal.count - n)))
            left -= widths[column]
        }
        return widths
    }

    private func widths(_ proposal: ProposedViewSize, _ cells: [LayoutSubview]) -> [CGFloat] {
        guard columns > 0 else { return [] }
        var ideal = Array(repeating: CGFloat(0), count: columns)
        for (n, cell) in cells.enumerated() {
            ideal[n % columns] = max(ideal[n % columns], cell.sizeThatFits(.unspecified).width.rounded(.up))
        }
        if let widest { return ideal.map { min($0, widest) } }
        // Asked how wide it is, the least it fits in (`ViewThatFits`).
        guard let width = proposal.width, width.isFinite else { return ideal.map { min($0, Self.narrowest) } }
        return Self.widths(ideal, in: width - Self.gap * CGFloat(columns - 1))
    }

    private func heights(_ widths: [CGFloat], _ cells: [LayoutSubview]) -> [CGFloat] {
        stride(from: 0, to: cells.count, by: max(columns, 1)).map { row in
            cells[row..<min(row + columns, cells.count)].enumerated().map { column, cell in
                cell.sizeThatFits(ProposedViewSize(width: widths[column], height: nil)).height
            }.max() ?? 0
        }
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let cells = subviews.filter { !$0[Line.self] }
        let widths = widths(proposal, cells)
        let wide = widths.reduce(0, +) + Self.gap * CGFloat(max(columns - 1, 0))
        let fitted = widest == nil ? proposal.width.flatMap { $0.isFinite ? max($0, wide) : nil } : nil
        return CGSize(width: fitted ?? wide,
                      height: heights(widths, cells).reduce(0) { $0 + $1 + 2 * Self.padding })
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let cells = subviews.filter { !$0[Line.self] }, lines = subviews.filter { $0[Line.self] }
        let widths = widths(ProposedViewSize(width: bounds.width, height: nil), cells)
        var y = bounds.minY
        for (row, height) in heights(widths, cells).enumerated() {
            if row > 0, row <= lines.count {
                lines[row - 1].place(at: CGPoint(x: bounds.minX, y: y),
                                     proposal: ProposedViewSize(width: bounds.width, height: nil))
            }
            var x = bounds.minX
            for (column, width) in widths.enumerated() where row * columns + column < cells.count {
                let side = sides[column], share: CGFloat = side == .leading ? 0 : side == .center ? 0.5 : 1
                cells[row * columns + column].place(at: CGPoint(x: x + width * share, y: y + Self.padding),
                                                    anchor: UnitPoint(x: share, y: 0),
                                                    proposal: ProposedViewSize(width: width, height: nil))
                x += width + Self.gap
            }
            y += height + 2 * Self.padding
        }
    }
}
