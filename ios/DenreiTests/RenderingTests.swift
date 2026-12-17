import Foundation
import Testing
@testable import Denrei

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

    @Test func aToolRowIsReadWithItsWholeCommand() {
        var tool = TimelineItem.Tool(
            name: "Bash", summary: "swift test…", input: .object(["command": .string("swift test --filter LoginTests\nrm -rf build")]),
            ok: nil)
        #expect(tool.spoken == "Bash: swift test --filter LoginTests\nrm -rf build")
        // As the Mac writes them: the tool's name first, then the command or its description.
        tool.summary = "Bash: swift test --filter LoginTests"
        #expect(tool.about == "swift test --filter LoginTests")
        #expect(tool.spoken == "Bash: swift test --filter LoginTests\nrm -rf build")
        tool.summary = "Bash: Run the tests"
        #expect(tool.about == "Run the tests")
        #expect(tool.spoken == "Bash: Run the tests, swift test --filter LoginTests\nrm -rf build")
        tool.summary = "Bash"
        #expect(tool.about.isEmpty)
        tool.summary = "Bashful"
        #expect(tool.about == "Bashful")
        tool.summary = "swift test…"
        #expect(tool.spokenState == "Running")
        tool.input = .object([:])
        tool.ok = true
        tool.diff = "@@ -1 +1,2 @@\n-a\n+b\n+c"
        #expect(tool.spoken == "Bash: swift test…")
        #expect(tool.spokenState == "Done, 2 lines added, 1 line removed")
        tool.summary = ""
        tool.ok = false
        tool.diff = nil
        #expect(tool.spoken == "Bash")
        #expect(tool.spokenState == "Failed")
    }

    /// The app has its Japanese, and English plurals.
    @Test func theAppHasItsJapanese() throws {
        let path = try #require(Bundle.main.path(forResource: "ja", ofType: "lproj"))
        let japanese = try #require(Bundle(path: path))
        #expect(japanese.localizedString(forKey: "Allow", value: nil, table: nil) == "許可")
        #expect(japanese.localizedString(forKey: "NSCameraUsageDescription", value: nil, table: "InfoPlist") != "NSCameraUsageDescription")
        // DenreiKit's, which the extensions use too.
        let kit = try #require(Bundle.main.url(forResource: "DenreiKit_DenreiKit", withExtension: "bundle").flatMap(Bundle.init(url:)))
        let kitJapanese = try #require(kit.path(forResource: "ja", ofType: "lproj").flatMap(Bundle.init(path:)))
        #expect(kitJapanese.localizedString(forKey: "Allow", value: nil, table: nil) == "許可")
        #expect(kitJapanese.localizedString(forKey: "%@ needs approval", value: nil, table: nil) == "%@：承認が必要です")
        for count in [1, 2] {
            #expect(String(localized: "\(count) lines added") == (count == 1 ? "1 line added" : "2 lines added"))
        }
    }
}
