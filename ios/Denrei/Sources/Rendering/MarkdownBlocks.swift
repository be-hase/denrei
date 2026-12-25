import Foundation

/// A Markdown document split into blocks. Inline styles inside a block are left to
/// `AttributedString(markdown:)`; this parser only finds the block structure, which is what
/// the system parser doesn't lay out.
enum MarkdownBlock: Equatable {
    case heading(level: Int, text: String)
    case paragraph(String)
    case code(language: String?, text: String)
    case list(ordered: Bool, start: Int, items: [ListItem])
    case quote([MarkdownBlock])
    case table(header: [String], rows: [[String]], sides: [Side])
    case rule

    /// The side a table's column is aligned to.
    nonisolated enum Side: Equatable { case leading, center, trailing }

    struct ListItem: Equatable {
        var checked: Bool?
        var blocks: [MarkdownBlock]
    }
}

enum MarkdownParser {
    static func parse(_ text: String) -> [MarkdownBlock] {
        let lines = text.replacingOccurrences(of: "\r\n", with: "\n").components(separatedBy: "\n")
        var i = 0
        return parseBlocks(lines, &i)
    }

    private static func parseBlocks(_ lines: [String], _ i: inout Int) -> [MarkdownBlock] {
        var blocks: [MarkdownBlock] = []
        var paragraph: [String] = []

        func flush() {
            if !paragraph.isEmpty {
                blocks.append(.paragraph(paragraph.joined(separator: "\n")))
                paragraph.removeAll()
            }
        }

        while i < lines.count {
            let line = lines[i]
            let trimmed = line.trimmingCharacters(in: .whitespaces)

            if trimmed.isEmpty {
                flush()
                i += 1
                continue
            }
            if let fence = codeFence(trimmed) {
                flush()
                i += 1
                var body: [String] = []
                let indent = line.prefix { $0 == " " }.count
                while i < lines.count {
                    let l = lines[i]
                    if l.trimmingCharacters(in: .whitespaces).hasPrefix(fence.marker) {
                        i += 1
                        break
                    }
                    body.append(String(l.dropFirst(min(indent, l.prefix { $0 == " " }.count))))
                    i += 1
                }
                blocks.append(.code(language: fence.language, text: body.joined(separator: "\n")))
                continue
            }
            if let h = heading(trimmed) {
                flush()
                blocks.append(.heading(level: h.level, text: h.text))
                i += 1
                continue
            }
            if isRule(trimmed) {
                flush()
                blocks.append(.rule)
                i += 1
                continue
            }
            if trimmed.hasPrefix(">") {
                flush()
                var inner: [String] = []
                while i < lines.count {
                    let t = lines[i].trimmingCharacters(in: .whitespaces)
                    guard t.hasPrefix(">") else { break }
                    var rest = t.dropFirst()
                    if rest.hasPrefix(" ") { rest = rest.dropFirst() }
                    inner.append(String(rest))
                    i += 1
                }
                var j = 0
                blocks.append(.quote(parseBlocks(inner, &j)))
                continue
            }
            if trimmed.hasPrefix("|"), i + 1 < lines.count, isTableDivider(lines[i + 1]) {
                flush()
                let header = cells(trimmed)
                var sides = cells(lines[i + 1]).map(side)
                sides = (sides + Array(repeating: .leading, count: header.count)).prefix(header.count).map { $0 }
                i += 2
                var rows: [[String]] = []
                while i < lines.count {
                    let t = lines[i].trimmingCharacters(in: .whitespaces)
                    guard t.hasPrefix("|") else { break }
                    var row = cells(t)
                    if row.count < header.count {
                        row += Array(repeating: "", count: header.count - row.count)
                    }
                    rows.append(Array(row.prefix(header.count)))
                    i += 1
                }
                blocks.append(.table(header: header, rows: rows, sides: sides))
                continue
            }
            if listMarker(line) != nil {
                flush()
                blocks.append(parseList(lines, &i))
                continue
            }
            paragraph.append(trimmed)
            i += 1
        }
        flush()
        return blocks
    }

    private static func parseList(_ lines: [String], _ i: inout Int) -> MarkdownBlock {
        guard let first = listMarker(lines[i]) else { return .paragraph(lines[i]) }
        var items: [MarkdownBlock.ListItem] = []
        while i < lines.count, let m = listMarker(lines[i]),
              m.ordered == first.ordered, m.indent == first.indent {
            var body = [m.rest]
            i += 1
            // Continuation and nested lines: indented past the marker, or blank lines inside.
            while i < lines.count {
                let l = lines[i]
                let indent = l.prefix { $0 == " " || $0 == "\t" }.count
                if l.trimmingCharacters(in: .whitespaces).isEmpty {
                    if i + 1 < lines.count,
                       lines[i + 1].prefix(while: { $0 == " " }).count > first.indent {
                        body.append("")
                        i += 1
                        continue
                    }
                    break
                }
                if indent > first.indent {
                    body.append(String(l.dropFirst(min(indent, m.contentIndent))))
                    i += 1
                } else {
                    break
                }
            }
            var checked: Bool?
            if let head = body.first {
                if head.hasPrefix("[ ] ") {
                    checked = false
                    body[0] = String(head.dropFirst(4))
                } else if head.lowercased().hasPrefix("[x] ") {
                    checked = true
                    body[0] = String(head.dropFirst(4))
                }
            }
            var j = 0
            items.append(.init(checked: checked, blocks: parseBlocks(body, &j)))
        }
        return .list(ordered: first.ordered, start: first.start, items: items)
    }

    private struct Marker {
        var ordered: Bool
        var start: Int
        var indent: Int
        var contentIndent: Int
        var rest: String
    }

    private static func listMarker(_ line: String) -> Marker? {
        let indent = line.prefix { $0 == " " }.count
        let body = line.dropFirst(indent)
        if let c = body.first, "-*+".contains(c), body.dropFirst().first == " " {
            return Marker(ordered: false, start: 1, indent: indent, contentIndent: indent + 2,
                          rest: String(body.dropFirst(2)))
        }
        let digits = body.prefix { $0.isASCII && $0.isNumber }
        if !digits.isEmpty, digits.count <= 9 {
            let after = body.dropFirst(digits.count)
            if let d = after.first, d == "." || d == ")", after.dropFirst().first == " " {
                return Marker(ordered: true, start: Int(digits) ?? 1, indent: indent,
                              contentIndent: indent + digits.count + 2,
                              rest: String(after.dropFirst(2)))
            }
        }
        return nil
    }

    private static func codeFence(_ trimmed: String) -> (marker: String, language: String?)? {
        for marker in ["```", "~~~"] where trimmed.hasPrefix(marker) {
            let info = trimmed.dropFirst(3).trimmingCharacters(in: .whitespaces)
            let language = info.split(separator: " ").first.map(String.init)
            return (marker, language?.isEmpty == false ? language : nil)
        }
        return nil
    }

    private static func heading(_ trimmed: String) -> (level: Int, text: String)? {
        let hashes = trimmed.prefix { $0 == "#" }.count
        guard (1...6).contains(hashes) else { return nil }
        let rest = trimmed.dropFirst(hashes)
        guard rest.isEmpty || rest.first == " " else { return nil }
        var text = rest.trimmingCharacters(in: .whitespaces)
        while text.hasSuffix("#") { text.removeLast() }
        return (hashes, text.trimmingCharacters(in: .whitespaces))
    }

    private static func isRule(_ trimmed: String) -> Bool {
        let chars = trimmed.filter { $0 != " " }
        guard chars.count >= 3, let c = chars.first, "-*_".contains(c) else { return false }
        return chars.allSatisfy { $0 == c }
    }

    private static func isTableDivider(_ line: String) -> Bool {
        let t = line.trimmingCharacters(in: .whitespaces)
        guard t.hasPrefix("|"), t.contains("-") else { return false }
        return t.allSatisfy { "|-: ".contains($0) }
    }

    /// What a column's divider says: `:---`, `:---:` or `---:`.
    private static func side(_ divider: String) -> MarkdownBlock.Side {
        guard divider.hasSuffix(":") else { return .leading }
        return divider.hasPrefix(":") ? .center : .trailing
    }

    private static func cells(_ row: String) -> [String] {
        var t = row.trimmingCharacters(in: .whitespaces)
        if t.hasPrefix("|") { t.removeFirst() }
        if t.hasSuffix("|") { t.removeLast() }
        // Split on pipes that aren't escaped.
        var out: [String] = []
        var cell = ""
        var escaped = false
        for c in t {
            if escaped {
                cell.append(c)
                escaped = false
            } else if c == "\\" {
                escaped = true
                cell.append(c)
            } else if c == "|" {
                out.append(cell.trimmingCharacters(in: .whitespaces))
                cell = ""
            } else {
                cell.append(c)
            }
        }
        out.append(cell.trimmingCharacters(in: .whitespaces))
        return out
    }
}
