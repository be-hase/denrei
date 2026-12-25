import SwiftUI
import Testing
@testable import Denrei

/// The colors of code: found by a library, so only that they come, and change nothing else.
@MainActor
struct CodeColorsTests {
    private func colored(_ code: String, _ language: String, dark: Bool = true) async -> AttributedString? {
        await CodeColors().color(.init(code: code, language: language, dark: dark))
    }

    private func colors(_ text: AttributedString?) -> Int {
        Set((text?.runs.compactMap(\.foregroundColor) ?? []).map { "\($0)" }).count
    }

    @Test(arguments: [
        ("swift", "func a(_ b: Int) -> String {\n    return \"日本 \\(b) <b>&amp;</b>\" // c\n}\n"),
        ("sh", "# a\ncurl -sS \"http://x\" | jq '.a'\n"), ("kotlin", "suspend fun a(): Int? = b?.c ?: 1"),
        ("JSON", "{\"a\": 1, \"b\": [true, null]}"), ("ts", "const a = `x${b}` as number\r\n// c\r\n"),
        ("yaml", "a: 1\n  # b\nc: \"d\""), ("sql", "SELECT 1 FROM a WHERE b = 'c' -- d"),
    ])
    func codeKeepsItsText(language: String, code: String) async {
        let text = await colored(code, language)
        #expect(text.map { String($0.characters) } == code)
        #expect(colors(text) > 1)
        // Its font, and with it its height, is the block's.
        #expect(text?.runs.allSatisfy { $0.font == nil && $0.uiKit.font == nil && $0.uiKit.paragraphStyle == nil } == true)
    }

    @Test func lettersWrittenInAnotherWayAreOtherCode() async {
        let composed = "let a = \"\u{e9}\"", split = "let a = \"e\u{301}\"", colors = CodeColors()
        for code in [composed, split] {
            let text = await colors.color(.init(code: code, language: "swift", dark: true))
            #expect(text.map { String($0.characters).utf8.elementsEqual(code.utf8) } == true)
        }
    }

    @Test func colorsStayInPlaceAfterAnAccentOfTheirOwn() async throws {
        let text = try #require(await colored("1\u{301} + 2; \"b\"", "js"))
        let string = text.runs.map { String(text[$0.range].characters) }.contains("\"b\"")
        #expect(string)
    }

    @Test func noColorsForWhatItDoesntKnow() async {
        #expect(colors(await colored("a b c", "no-such-language")) <= 1)
        #expect(await colored("", "swift") == nil)
        #expect(await colored(String(repeating: "a ", count: CodeColors.most), "swift") == nil)
    }
}
