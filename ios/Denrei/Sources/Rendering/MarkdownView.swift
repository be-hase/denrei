import SwiftUI
import UIKit

/// Renders Markdown natively: blocks laid out by `MarkdownParser`, inline styles from
/// `AttributedString`.
struct MarkdownView: View {
    let blocks: [MarkdownBlock]
    var secondary = false

    init(_ markdown: String, secondary: Bool = false) {
        self.blocks = MarkdownParser.parse(markdown)
        self.secondary = secondary
    }

    init(blocks: [MarkdownBlock], secondary: Bool = false) {
        self.blocks = blocks
        self.secondary = secondary
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(blocks.enumerated()), id: \.offset) { _, block in
                BlockView(block: block)
            }
        }
        .foregroundStyle(secondary ? .secondary : .primary)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Inline Markdown as an attributed string; plain text when it doesn't parse.
func inlineMarkdown(_ text: String) -> AttributedString {
    let options = AttributedString.MarkdownParsingOptions(
        interpretedSyntax: .inlineOnlyPreservingWhitespace,
        failurePolicy: .returnPartiallyParsedIfPossible
    )
    return (try? AttributedString(markdown: text, options: options)) ?? AttributedString(text)
}

private struct BlockView: View {
    let block: MarkdownBlock

    var body: some View {
        switch block {
        case let .heading(level, text):
            Text(inlineMarkdown(text))
                .font(level == 1 ? .title2.bold() : level == 2 ? .title3.bold() : .headline)
                .padding(.top, 4)
        case let .paragraph(text):
            Text(inlineMarkdown(text))
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
        case let .code(language, text):
            CodeBlockView(language: language, code: text)
        case let .list(ordered, start, items):
            VStack(alignment: .leading, spacing: 4) {
                ForEach(Array(items.enumerated()), id: \.offset) { index, item in
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Group {
                            if let checked = item.checked {
                                Image(systemName: checked ? "checkmark.square" : "square")
                                    .accessibilityLabel(checked ? "Done" : "To do")
                            } else {
                                Text(ordered ? "\(start + index)." : "•")
                            }
                        }
                        .monospacedDigit()
                        .foregroundStyle(.secondary)
                        MarkdownView(blocks: item.blocks)
                    }
                }
            }
        case let .quote(inner):
            HStack(spacing: 8) {
                RoundedRectangle(cornerRadius: 1.5).fill(.quaternary).frame(width: 3)
                MarkdownView(blocks: inner, secondary: true)
            }
        case let .table(header, rows):
            TableBlockView(header: header, rows: rows)
        case .rule:
            Divider()
        }
    }
}

struct CodeBlockView: View {
    let language: String?
    let code: String
    @State private var expanded = false

    private static let collapsedLines = 30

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
                Text(shown)
                    .font(.system(.footnote, design: .monospaced))
                    .textSelection(.enabled)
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
    }
}

private struct TableBlockView: View {
    let header: [String]
    let rows: [[String]]

    var body: some View {
        ScrollView(.horizontal) {
            Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 6) {
                GridRow {
                    ForEach(Array(header.enumerated()), id: \.offset) { _, cell in
                        Text(inlineMarkdown(cell)).bold()
                    }
                }
                Divider()
                ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                    GridRow {
                        ForEach(Array(row.enumerated()), id: \.offset) { _, cell in
                            Text(inlineMarkdown(cell))
                        }
                    }
                }
            }
            .font(.footnote)
            .padding(10)
        }
        .background(.fill.quaternary, in: RoundedRectangle(cornerRadius: 8))
    }
}
