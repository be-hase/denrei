import Testing
@testable import RCA

@MainActor
struct MarkdownParserTests {
    @Test func blocks() {
        let md = """
        # Title

        Some *text*
        on two lines.

        - one
        - two
          continued

        1. first
        2. second

        ```swift
        let x = 1
        ```

        > quoted

        | a | b |
        |---|---|
        | 1 | 2 \\| 3 |

        ---
        """
        let blocks = MarkdownParser.parse(md)
        #expect(blocks.count == 8)
        #expect(blocks[0] == .heading(level: 1, text: "Title"))
        #expect(blocks[1] == .paragraph("Some *text*\non two lines."))
        guard case let .list(ordered, _, items) = blocks[2] else { Issue.record("not a list"); return }
        #expect(!ordered)
        #expect(items.count == 2)
        #expect(items[1].blocks == [.paragraph("two\ncontinued")])
        guard case let .list(true, start, numbered) = blocks[3] else { Issue.record("not ordered"); return }
        #expect(start == 1 && numbered.count == 2)
        #expect(blocks[4] == .code(language: "swift", text: "let x = 1"))
        #expect(blocks[5] == .quote([.paragraph("quoted")]))
        #expect(blocks[6] == .table(header: ["a", "b"], rows: [["1", "2 \\| 3"]]))
        #expect(blocks[7] == .rule)
    }

    @Test func unclosedFenceRunsToTheEnd() {
        #expect(MarkdownParser.parse("```\na\nb") == [.code(language: nil, text: "a\nb")])
    }

    @Test func tasksAndNesting() {
        let blocks = MarkdownParser.parse("- [x] done\n- [ ] todo\n  - nested")
        guard case let .list(_, _, items) = blocks.first else { Issue.record("not a list"); return }
        #expect(items[0].checked == true)
        #expect(items[1].checked == false)
        guard case .list = items[1].blocks.last else { Issue.record("no nested list"); return }
    }
}

@MainActor
struct UnifiedDiffTests {
    @Test func lineNumbersAndStats() {
        let diff = """
        --- a/x
        +++ b/x
        @@ -10,3 +10,3 @@
         same
        -old
        +new
         tail
        """
        let lines = UnifiedDiff.parse(diff)
        #expect(lines.map(\.kind) == [.file, .file, .hunk, .context, .removed, .added, .context])
        #expect(lines[3].old == 10 && lines[3].new == 10)
        #expect(lines[4].old == 11 && lines[4].new == nil)
        #expect(lines[5].new == 11)
        #expect(lines[6].old == 12 && lines[6].new == 12)
        let stats = UnifiedDiff.stats(lines)
        #expect(stats.added == 1 && stats.removed == 1)
    }
}
