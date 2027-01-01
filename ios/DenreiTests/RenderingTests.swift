import Foundation
import SwiftUI
import Testing
import UIKit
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
        #expect(shown("[below](#below)") == ("below", 0))
        #expect(shown("[docs](https://example.com/a:12#L3)") == ("docs", 1))
    }

    @Test func aLinkOpensTheWebOrAMailAndNothingElse() {
        func opens(_ link: String) -> Bool {
            let text = inlineMarkdown("[here](\(link))")
            #expect(String(text.characters) == "here")
            return text.runs.contains { $0.link != nil }
        }
        #expect(["https://example.com", "http://example.com", "HTTPS://example.com", "mailto:a@example.com"].allSatisfy(opens))
        #expect(!["tel:117", "sms:117", "facetime:a@example.com", "shortcuts://run-shortcut?name=a", "denrei://pair?v=2", "javascript:alert(1)",
                  "data:text/html,a"].contains(where: opens))
        #expect(inlineMarkdown("<tel:117>").runs.allSatisfy { $0.link == nil })
    }

    @Test func aBreakInACellIsOneButNotInCode() {
        #expect(String(inlineMarkdown("a<br>b<br/>c `<br>`").characters) == "a\nb\nc <br>")
        #expect(String(inlineMarkdown("**a<br />b** ``x`<br>``").characters) == "a\nb x`<br>")
    }

    @Test func blocksOfTextAreOneToSelectIn() {
        let text = "# Title\n\nOne\nand more\n\n1. first\n2. second\n   - inner\n\n```\ncode\n```\n\nafter\n\n- [x] done\n\n> quoted"
        let pieces = MarkdownBlock.pieces(MarkdownParser.parse(text))
        #expect(pieces.map(\.count) == [3, 1, 1, 1, 1])
        let shown = TextStyles(size: .large).text(.blocks(pieces[0], secondary: false))
        #expect(shown.string == "Title\nOne\nand more\n1.\tfirst\n2.\tsecond\n•\tinner")
        #expect(SelectableTextView.words(shown) == "Title\nOne\nand more\n1. first\n2. second\n• inner")
        // A tab of the text's own stays one.
        #expect(SelectableTextView.words(TextStyles(size: .large).text(.plain("a\tb"))) == "a\tb")
    }

    @Test func whatIsInAListIsIndented() {
        let text = TextStyles(size: .large).text(.blocks(MarkdownParser.parse("before\n\n- one\n\n  more\n  - inner\n- - both\n\nafter"), secondary: false))
        #expect(text.string == "before\n•\tone\nmore\n•\tinner\n•\t•\tboth\nafter")
        var lines: [String: NSParagraphStyle] = [:]
        (text.string as NSString).enumerateSubstrings(in: NSRange(location: 0, length: text.length), options: .byParagraphs) { line, range, _, _ in
            lines[line ?? ""] = text.attribute(.paragraphStyle, at: range.location, effectiveRange: nil) as? NSParagraphStyle
        }
        func indents(_ line: String) -> [CGFloat] { lines[line].map { [$0.firstLineHeadIndent, $0.headIndent] } ?? [] }
        let inner = indents("•\tone").last ?? 0
        let mark = indents("•\tone").first ?? 0
        #expect(inner > mark && mark > 0)
        #expect(indents("before") == [0, 0] && indents("after") == [0, 0])
        #expect(indents("•\tone") == [mark, inner])
        #expect(indents("more") == [inner, inner])
        #expect(indents("•\tinner") == [inner + mark, 2 * inner])
        #expect(indents("•\t•\tboth") == [mark, 2 * inner])
        #expect(lines["•\t•\tboth"]?.tabStops.map(\.location) == [inner + mark, 2 * inner])
    }

    /// A heading is nearer to what it is over than to what is above it, also one that is a line in bold.
    @Test func whatBelongsTogetherIsCloser() {
        func spaces(_ text: String) -> [CGFloat] {
            let blocks = MarkdownParser.parse(text)
            return zip(blocks, blocks.dropFirst()).map { TextStyles.space(from: $0, to: $1, inItem: false) }
        }
        #expect(spaces("one\n\n## h\n\ntwo\n\nthree\n\n- a") == [30, 10, 22, 12])
        #expect(spaces("- a\n\n**h**\n\n- b") == [30, 10])
        #expect(spaces("one\n\n__h__\n\ntwo") == [30, 10])
        #expect(spaces("one\n\n**a** and **b**\n\ntwo") == [22, 22])
        #expect(spaces("one\n\n****\n\ntwo").allSatisfy { $0 != 30 })
    }

    /// New colors, or more at the end, leave what is selected.
    @Test func aSelectionStaysAsTheTextIsShownAgain() {
        let view = SelectableTextView()
        view.show(.code(AttributedString("let x = 1")), size: .large)
        view.selectedRange = NSRange(location: 4, length: 1)
        var colored = AttributedString("let x = 1")
        colored.foregroundColor = .red
        view.show(.code(colored), size: .large)
        #expect(view.selectedRange == NSRange(location: 4, length: 1))
        view.show(.code(AttributedString("let x = 1\nlet y = 2")), size: .large)
        #expect(view.selectedRange == NSRange(location: 4, length: 1))
        view.show(.code(AttributedString("var y = 1")), size: .large)
        #expect(view.selectedRange.length == 0)
    }

    /// As tall and as wide as `Text` makes the same.
    @Test func textToSelectInIsSetAsTextIs() {
        func size(_ view: some View, _ width: CGFloat) -> CGSize {
            UIHostingController(rootView: view).sizeThatFits(in: CGSize(width: width, height: 5000))
        }
        let texts = ["One line", "The quick brown fox jumps over the lazy dog, and then goes on to the next line.",
                     "商品の個数が計算に入っていませんでした。修正後は次のようになります。\nつぎの行"]
        for text in texts {
            for width in [180.0, 276, 370] {
                for (old, new) in [(size(Text(text), width), size(SelectableText(content: .plain(text)), width)),
                                   (size(Text(text).lineSpacing(4), width), size(MarkdownView(text).fixedSize(horizontal: false, vertical: true), width))] {
                    #expect(abs(old.height - new.height) < 1, "\(text) in \(width): \(old) \(new)")
                }
            }
        }
        struct Stacked: View {
            var body: some View {
                VStack(alignment: .leading, spacing: 0) {
                    Text(verbatim: "one")
                    VStack(spacing: 10) { Text(verbatim: "a"); Text(verbatim: "b") }.padding(.top, 12)
                    Text(verbatim: "h").font(.title3.bold()).padding(.top, 30)
                    Text(verbatim: "two").padding(.top, 10)
                    Text(verbatim: "three").padding(.top, 22)
                }
                .lineSpacing(4)
            }
        }
        #expect(abs(size(Stacked(), 370).height - size(MarkdownView("one\n\n- a\n- b\n\n## h\n\ntwo\n\nthree"), 370).height) < 1)
    }

    /// The last line is drawn, though the view ends right under its letters.
    @Test func textToSelectInIsDrawnToItsEnd() async throws {
        let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        for text in ["One line", "The quick brown fox jumps over the lazy dog, and then goes on to the next line.",
                     "商品の個数が計算に入っていませんでした。修正後は次のようになります。"] {
            let window = UIWindow(windowScene: scene)
            window.rootViewController = UIHostingController(rootView: SelectableText(content: .plain(text)).frame(width: 200))
            window.isHidden = false
            defer { window.isHidden = true }
            window.layoutIfNeeded()
            func find(_ view: UIView) -> UIView? { view is SelectableTextView ? view : view.subviews.lazy.compactMap(find).first }
            let view = try #require(find(window))
            let rect = view.convert(view.bounds, to: nil)
            #expect(await eventually(.seconds(3)) { hasInk(window, in: CGRect(x: rect.minX, y: rect.maxY - 18, width: rect.width, height: 12)) },
                    "\(text) ends without its last line")
        }
    }

    /// Whether `window` has anything but its background in `rect`.
    private func hasInk(_ window: UIWindow, in rect: CGRect) -> Bool {
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        let image = UIGraphicsImageRenderer(bounds: rect.integral, format: format).image { _ in
            window.drawHierarchy(in: window.bounds, afterScreenUpdates: true)
        }
        guard let drawn = image.cgImage else { return false }
        var pixels = [UInt8](repeating: 0, count: drawn.width * drawn.height)
        let context = CGContext(data: &pixels, width: drawn.width, height: drawn.height, bitsPerComponent: 8, bytesPerRow: drawn.width,
                                space: CGColorSpaceCreateDeviceGray(), bitmapInfo: CGImageAlphaInfo.none.rawValue)
        context?.draw(drawn, in: CGRect(x: 0, y: 0, width: drawn.width, height: drawn.height))
        return Int(pixels.max() ?? 0) - Int(pixels.min() ?? 0) > 100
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
        tool = TimelineItem.Tool(name: "Bash", summary: "swift test…", input: .object([:]), diff: "@@ -1 +1,2 @@\n-a\n+b\n+c", ok: true)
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

@MainActor
struct SelectableTextTests {
    /// In the size it asks for, the text has the lines it was measured with: one more has no room, and
    /// isn't drawn.
    @Test(arguments: ["en", "ja"]) func itsSizeHoldsAllLines(language: String) {
        let view = SelectableTextView()
        view.show(.blocks(MarkdownParser.parse("""
        - **トップページ:** `/private/tmp/denrei-proj/live6/shop/index.html`
        - **朗読会のページ:** `/private/tmp/denrei-proj/live6/shop/events.html`
        """), secondary: false), size: .large)
        let text = NSMutableAttributedString(attributedString: view.attributedText)
        text.addAttribute(.languageIdentifier, value: language, range: NSRange(location: 0, length: text.length))
        view.attributedText = text
        let cut = stride(from: CGFloat(200), through: 440, by: 1).filter { width in
            let size = view.size(within: width, scale: 3)
            return view.sizeThatFits(CGSize(width: size.width, height: .greatestFiniteMagnitude)).height > size.height
        }
        #expect(cut.isEmpty)
    }

    @Test func itIsNoWiderThanItsLines() {
        let view = SelectableTextView()
        view.show(.plain("One\nTwo"), size: .large)
        #expect(view.size(within: 300, scale: 3).width < 60)
    }
}
