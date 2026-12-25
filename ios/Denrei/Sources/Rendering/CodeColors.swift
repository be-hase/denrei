import HighlightSwift
import SwiftUI

/// Colors code by its language, with highlight.js on the device, and keeps what it colored: a block
/// is made anew each time it is scrolled to.
@MainActor final class CodeColors {
    static let shared = CodeColors()

    struct Block: Hashable {
        var code: String
        /// As the Markdown names it. Where it names none, none is guessed: highlight.js is wrong more
        /// often than right about the short pieces agents write, and many aren't code.
        var language: String
        var dark: Bool

        /// The same bytes: strings are equal too that write a letter in another way.
        static func == (a: Block, b: Block) -> Bool {
            a.dark == b.dark && a.language == b.language && a.code.utf8.elementsEqual(b.code.utf8)
        }

        func hash(into hasher: inout Hasher) {
            hasher.combine(dark)
            hasher.combine(language)
            for byte in code.utf8 { hasher.combine(byte) }
        }
    }

    /// Longer code is shown in one color: the colors are read on the main thread, some 40
    /// milliseconds for this much. What is folded to 30 lines is mostly far below it.
    static let most = 8_000
    private static let kept = 200

    private let highlight = Highlight()
    private var colored: [Block: AttributedString] = [:]
    private var order: [Block] = []

    /// `block` as colored before.
    func known(_ block: Block) -> AttributedString? { colored[block] }

    /// `block` in colors; `nil` in one color: a language not known, or a failure.
    func color(_ block: Block) async -> AttributedString? {
        if let known = colored[block] { return known }
        guard !block.code.isEmpty, block.code.utf8.count <= Self.most,
              let result = try? await highlight.request(
                block.code, mode: .languageAliasIgnoreIllegal(block.language.lowercased()),
                colors: block.dark ? .dark(.xcode) : .light(.xcode))
        else { return nil }
        // Asked for by another view meanwhile.
        if let known = colored[block] { return known }
        // Only the colors: the text keeps its font and its height. By scalars: a color may start
        // inside a letter, at its accent.
        var out = AttributedString(block.code)
        var at = out.startIndex
        for run in result.attributedText.runs {
            let count = result.attributedText.unicodeScalars[run.range].count
            let end = out.unicodeScalars.index(at, offsetBy: count, limitedBy: out.endIndex) ?? out.endIndex
            if let color = run.uiKit.foregroundColor { out[at..<end].foregroundColor = Color(uiColor: color) }
            at = end
        }
        if order.count == Self.kept { colored[order.removeFirst()] = nil }
        colored[block] = out
        order.append(block)
        return out
    }
}
