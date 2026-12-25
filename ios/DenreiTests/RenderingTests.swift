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
        #expect(blocks[6] == .table(header: ["a", "b"], rows: [["1", "2 \\| 3"]], sides: [.leading, .leading]))
        #expect(blocks[7] == .rule)
    }

    @Test func aTablesColumnsAreAlignedAsItSays() {
        let blocks = MarkdownParser.parse("| a | b | c | d |\n| --- | ---: | :-: |\n| 1 | 2 | 3 | 4 |")
        #expect(blocks == [.table(header: ["a", "b", "c", "d"], rows: [["1", "2", "3", "4"]],
                                  sides: [.leading, .trailing, .center, .leading])])
    }

    @Test func aLinkToAFileOnTheMacIsItsName() throws {
        func shown(_ text: String) -> (String, links: Int) {
            let a = inlineMarkdown(text)
            return (String(a.characters), a.runs.count { $0.link != nil })
        }
        #expect(shown("see [price.swift](/Users/me/price.swift:42).") == ("see price.swift:42.", 0))
        #expect(shown("[price.swift:42](/Users/me/price.swift:42)") == ("price.swift:42", 0))
        #expect(shown("[README.md](README.md#L12)") == ("README.md:12", 0))
        #expect(shown("[README.md](docs/README.md)") == ("README.md", 0))
        #expect(shown("[logo](a.svg#Logo)") == ("logo", 0))
        #expect(shown("[**Foo**.swift](/Users/me/Foo.swift#L42)") == ("Foo.swift:42", 0))
        #expect(shown("[below](#below)") == ("below", 1))
        #expect(shown("[docs](https://example.com/a:12#L3)") == ("docs", 1))
    }

    @Test func aBreakInACellIsOneButNotInCode() {
        #expect(String(inlineMarkdown("a<br>b<br/>c `<br>`").characters) == "a\nb\nc <br>")
        #expect(String(inlineMarkdown("**a<br />b** ``x`<br>``").characters) == "a\nb x`<br>")
    }

    @Test func aDiffsFileNamesAreNoLinesOfIt() {
        let diff = CodeBlockView.diff("--- a/x\n+++ b/x\n@@ -1 +1 @@\n--- gone\n+here")
        let colored = diff.runs.filter { $0.foregroundColor != nil }.map { String(diff[$0.range].characters) }
        #expect(colored == ["\n--- gone", "\n+here"])
    }

    @Test func aTablesWideColumnsAreNarrowedEvenlyToFit() {
        #expect(TableLayout.widths([40, 60], in: 300) == [40, 60])
        #expect(TableLayout.widths([40, 500, 400], in: 300) == [40, 130, 130])
        #expect(TableLayout.widths([500, 100, 400], in: 300) == [100, 100, 100])
        #expect(TableLayout.widths([500, 20, 100], in: 300) == [180, 20, 100])
        #expect(TableLayout.widths([], in: 300) == [])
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

    @Test func pathsUnderTheSessionsDirectoryAreShownRelativeToIt() {
        let cwd = "/Users/me/src/shop"
        let relative = { (path: String) in TimelineItem.Tool.relative(path, under: cwd) }
        #expect(relative("/Users/me/src/shop/src/cart.ts") == "src/cart.ts")
        #expect(TimelineItem.Tool.relative("/Users/me/src/shop/a", under: "/Users/me/src/shop/") == "a")
        // Only a clean path under it: not one that only starts the same, leaves it again, or
        // names the directory itself.
        #expect(relative("/Users/me/src/shopping/x") == nil)
        #expect(relative("/Users/me/src/shop//src/a") == nil)
        #expect(relative("/Users/me/src/shop/../other/a") == nil)
        #expect(relative("/Users/me/src/shop/./a") == nil)
        #expect(relative("/Users/me/src/shop/") == nil)
        #expect(relative("/Users/me/src/shop") == nil)
        #expect(relative("/etc/hosts") == nil)
        // Under the root, a path stays whole.
        #expect(TimelineItem.Tool.relative("/x/y", under: "/") == nil)

        var tool = TimelineItem.Tool(name: "Edit", summary: "Edit /Users/me/src/shop/src/cart.ts", input: .null, ok: true)
        #expect(tool.about(under: cwd) == "src/cart.ts")
        // VoiceOver keeps the whole path.
        #expect(tool.spoken == "Edit: /Users/me/src/shop/src/cart.ts")
        // A search pattern stays as it is, even when it reads as a path.
        tool = TimelineItem.Tool(name: "Grep", summary: "Grep /Users/me/src/shop/src", input: .null, ok: true)
        #expect(tool.about(under: cwd) == "/Users/me/src/shop/src")
        tool = TimelineItem.Tool(name: "Bash", summary: "Bash: cat /Users/me/src/shop/a", input: .null, ok: true)
        #expect(tool.about(under: cwd) == "cat /Users/me/src/shop/a")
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
        #expect(kitJapanese.localizedString(forKey: "The Mac closed the connection.", value: nil, table: nil) == "Macが接続を閉じました。")
        for count in [1, 2] {
            #expect(String(localized: "\(count) lines added") == (count == 1 ? "1 line added" : "2 lines added"))
        }
    }
}
