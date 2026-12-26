import SwiftUI
import UIKit

/// Text of which any part can be selected and copied: `Text` offers all of it or nothing.
struct SelectableText: View {
    enum Content: Equatable {
        /// Text with nothing but text in it (`MarkdownBlock.isText`), so that a selection can go from one
        /// block to the next.
        case blocks([MarkdownBlock], secondary: Bool)
        case plain(String)
        /// A command's instruction as typed, its name in a monospaced face: `/review-pr 42`. Not in
        /// the accent color, which is too faint on the bubble's.
        case command(String, args: String)
        /// Code, a line of it as long as it is.
        case code(AttributedString)
    }

    let content: Content
    @Environment(\.dynamicTypeSize) private var size

    var body: some View {
        // UIKit leaves the room between lines under the last one too. It isn't drawn without that room.
        SelectableTextRepresentable(content: content, size: size)
            .padding(.bottom, -TextStyles(size: size).lastFont(content).leading)
    }
}

private struct SelectableTextRepresentable: UIViewRepresentable {
    let content: SelectableText.Content
    let size: DynamicTypeSize

    func makeUIView(context: Context) -> SelectableTextView { SelectableTextView() }

    func updateUIView(_ view: SelectableTextView, context: Context) {
        view.show(content, size: size)
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: SelectableTextView, context: Context) -> CGSize? {
        uiView.size(within: proposal.width.map { max($0, 1) } ?? .greatestFiniteMagnitude, scale: context.environment.displayScale)
    }
}

final class SelectableTextView: UITextView {
    /// The one with the selection.
    private static weak var selecting: SelectableTextView?

    private var shown: (content: SelectableText.Content, size: DynamicTypeSize)?

    init() {
        super.init(frame: .zero, textContainer: nil)
        isEditable = false
        isScrollEnabled = false
        backgroundColor = .clear
        textContainerInset = .zero
        textContainer.lineFragmentPadding = 0
        setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    /// Nothing changes, and what is selected stays, when it shows `content` already.
    func show(_ content: SelectableText.Content, size: DynamicTypeSize) {
        guard shown?.content != content || shown?.size != size else { return }
        shown = (content, size)
        // The same words with new colors, or with more after them: what is selected stays so.
        let selected = selectedRange
        let words = selected.length > 0 ? attributedText.attributedSubstring(from: selected).string : nil
        let text = TextStyles(size: size).text(content)
        attributedText = text
        if let words, NSMaxRange(selected) <= text.length, text.attributedSubstring(from: selected).string == words {
            selectedRange = selected
        }
        invalidateIntrinsicContentSize()
    }

    /// How large it is within `width`: no wider than its lines, unless they break elsewhere then. A line
    /// more has no room, and isn't drawn.
    func size(within width: CGFloat, scale: CGFloat) -> CGSize {
        let size = sizeThatFits(CGSize(width: width, height: .greatestFiniteMagnitude))
        func up(_ length: CGFloat) -> CGFloat { (length * scale).rounded(.up) / scale }
        let lines = min(up(size.width), width)
        let breaks = lines < width
            && sizeThatFits(CGSize(width: lines, height: .greatestFiniteMagnitude)).height > size.height
        return CGSize(width: breaks ? width : lines, height: up(size.height))
    }

    override func becomeFirstResponder() -> Bool {
        let became = super.becomeFirstResponder()
        if became { Self.selecting = self }
        return became
    }

    /// Whether a tap at `point`, in the window, is on the text a part of which is selected: that is for
    /// the text's own menu.
    static func selects(at point: CGPoint) -> Bool {
        guard let view = selecting, view.isFirstResponder, view.selectedRange.length > 0 else { return false }
        return view.convert(view.bounds, to: nil).contains(point)
    }

    /// The words alone, without fonts and colors.
    override func copy(_ sender: Any?) {
        UIPasteboard.general.string = Self.words(attributedText.attributedSubstring(from: selectedRange))
    }

    /// `text` as it is pasted: the gap after a list's mark is a space.
    static func words(_ text: NSAttributedString) -> String {
        let out = NSMutableAttributedString(attributedString: text)
        out.enumerateAttribute(.listMark, in: NSRange(location: 0, length: out.length), options: .reverse) { mark, range, _ in
            guard mark != nil else { return }
            out.mutableString.replaceOccurrences(of: "\t", with: " ", range: range)
        }
        return out.string
    }
}

extension NSAttributedString.Key {
    /// On a list's bullet or number, and the gap after it.
    static let listMark = NSAttributedString.Key("denrei.listMark")
}

/// The fonts of a text size, and blocks of Markdown set in them.
struct TextStyles {
    private let traits: UITraitCollection

    init(size: DynamicTypeSize) {
        traits = UITraitCollection(preferredContentSizeCategory: UIContentSizeCategory(size))
    }

    /// The room at the sides of a session's texts, and of what else is on its screen.
    static let side: CGFloat = 20
    /// Room between the lines: Japanese text fills its lines from top to bottom.
    static let lineSpacing: CGFloat = 4
    static let blockSpacing: CGFloat = 22
    static let itemSpacing: CGFloat = 10
    /// How far in a list's marks are, and the room after them.
    static let beforeMark: CGFloat = 8
    static let afterMark: CGFloat = 8
    private static let tint = UIColor { UIColor.label.resolvedColor(with: $0).withAlphaComponent(0.12) }

    func font(_ style: UIFont.TextStyle, bold: Bool = false, italic: Bool = false, design: UIFontDescriptor.SystemDesign = .default) -> UIFont {
        let font = UIFont.preferredFont(forTextStyle: style, compatibleWith: traits)
        return self.font(font.fontDescriptor.withDesign(design) ?? font.fontDescriptor, bold: bold, italic: italic)
    }

    private func font(_ descriptor: UIFontDescriptor, bold: Bool, italic: Bool) -> UIFont {
        var with = descriptor.symbolicTraits
        if bold { with.insert(.traitBold) }
        if italic { with.insert(.traitItalic) }
        return UIFont(descriptor: descriptor.withSymbolicTraits(with) ?? descriptor, size: 0)
    }

    func heading(_ level: Int) -> UIFont {
        level == 1 ? font(.title2, bold: true) : level == 2 ? font(.title3, bold: true) : font(.headline)
    }

    /// The room between two blocks: what belongs together is closer. In a list's item (`inItem`) all are
    /// as close as the items.
    static func space(from above: MarkdownBlock, to below: MarkdownBlock, inItem: Bool) -> CGFloat {
        if inItem { return itemSpacing }
        if above.isTitle { return 10 }
        if below.isTitle { return 30 }
        if case .paragraph = above, case .list = below { return 12 }
        return blockSpacing
    }

    /// A list's bullet or number.
    func mark(_ index: Int, ordered: Bool, start: Int) -> NSAttributedString {
        let size = font(.body).pointSize
        return NSAttributedString(string: ordered ? "\(start + index)." : "•", attributes: [
            .font: UIFont.monospacedDigitSystemFont(ofSize: size, weight: ordered ? .regular : .black),
            .foregroundColor: ordered ? UIColor.secondaryLabel : .label])
    }

    /// The font of the last line of `content`.
    func lastFont(_ content: SelectableText.Content) -> UIFont {
        switch content {
        case let .blocks(blocks, _): if case let .heading(level, _) = blocks.last { heading(level) } else { font(.body) }
        case .plain, .command: font(.body)
        case .code: font(.footnote, design: .monospaced)
        }
    }

    /// The language of the app, by which Japanese is set as `Text` sets it.
    private static let language = Bundle.main.preferredLocalizations.first ?? "en"

    /// `spacing` between the lines in all: UIKit adds it to what the font has of its own.
    private static func paragraph(_ font: UIFont, spacing: CGFloat?) -> NSMutableParagraphStyle {
        let style = NSMutableParagraphStyle()
        style.lineBreakStrategy = .standard
        if let spacing { style.lineSpacing = max(0, spacing - font.leading) }
        return style
    }

    func text(_ content: SelectableText.Content) -> NSAttributedString {
        let out = NSMutableAttributedString(attributedString: set(content))
        out.addAttribute(.languageIdentifier, value: Self.language, range: NSRange(location: 0, length: out.length))
        return out
    }

    private func set(_ content: SelectableText.Content) -> NSAttributedString {
        switch content {
        case let .blocks(blocks, secondary):
            let out = NSMutableAttributedString()
            add(blocks, to: out, color: secondary ? .secondaryLabel : .label, indent: 0, marks: [], before: 0, inItem: false)
            return out
        case let .plain(text):
            let body = font(.body)
            return NSAttributedString(string: text, attributes: [
                .font: body, .foregroundColor: UIColor.label, .paragraphStyle: Self.paragraph(body, spacing: nil)])
        case let .command(name, args):
            let mono = UIFont.monospacedSystemFont(ofSize: font(.body).pointSize, weight: .semibold)
            let out = NSMutableAttributedString(string: name, attributes: [.font: mono, .foregroundColor: UIColor.label])
            if !args.isEmpty { out.append(set(.plain(" " + args))) }
            return out
        case let .code(text):
            let font = font(.footnote, design: .monospaced)
            let out = NSMutableAttributedString(attributedString: attributed(text, font, .label))
            out.addAttribute(.paragraphStyle, value: Self.paragraph(font, spacing: 2), range: NSRange(location: 0, length: out.length))
            return out
        }
    }

    /// A list's bullet or number, and how far in it is.
    private typealias Mark = (text: NSAttributedString, indent: CGFloat)

    /// Adds `blocks`, `indent` in, the first of them after `marks` and with `before` above it.
    private func add(_ blocks: [MarkdownBlock], to out: NSMutableAttributedString, color: UIColor, indent: CGFloat,
                     marks: [Mark], before: CGFloat, inItem: Bool) {
        var marks = marks, above: MarkdownBlock?
        for block in blocks.isEmpty ? [.paragraph("")] : blocks {
            let before = above.map { Self.space(from: $0, to: block, inItem: inItem) } ?? before
            switch block {
            case let .heading(level, text):
                add(text, heading(level), to: out, color: color, indent: indent, marks: marks, before: before, heading: level)
            case let .paragraph(text):
                add(text, font(.body), to: out, color: color, indent: indent, marks: marks, before: before)
            case let .list(ordered, start, items):
                for (index, item) in items.enumerated() {
                    let mark = mark(index, ordered: ordered, start: start)
                    let at = indent + Self.beforeMark
                    // A list right at the start of an item is on the line of that one's mark.
                    add(item.blocks, to: out, color: color, indent: at + (mark.size().width + Self.afterMark).rounded(.up),
                        marks: (index == 0 ? marks : []) + [(mark, at)], before: index == 0 ? before : Self.itemSpacing, inItem: true)
                }
            case .code, .quote, .table, .rule:
                break // Not text (`MarkdownBlock.isText`).
            }
            marks = []
            above = block
        }
    }

    /// Adds one block's text. Each of its lines is a paragraph to UIKit, so the space between blocks is
    /// above the first of them only.
    private func add(_ text: String, _ font: UIFont, to out: NSMutableAttributedString, color: UIColor, indent: CGFloat,
                     marks: [Mark], before: CGFloat, heading: Int? = nil) {
        if out.length > 0 { out.append(NSAttributedString(string: "\n", attributes: [.font: font])) }
        let from = out.length
        for mark in marks {
            let marked = NSMutableAttributedString(attributedString: mark.text)
            marked.append(NSAttributedString(string: "\t", attributes: [.font: font]))
            marked.addAttribute(.listMark, value: true, range: NSRange(location: 0, length: marked.length))
            out.append(marked)
        }
        out.append(attributed(inlineMarkdown(text), font, color))
        let all = NSRange(location: from, length: out.length - from)
        if let heading { out.addAttribute(.accessibilityTextHeadingLevel, value: min(heading, 6), range: all) }

        func style(first: Bool) -> NSParagraphStyle {
            let style = Self.paragraph(font, spacing: Self.lineSpacing)
            style.headIndent = indent
            style.firstLineHeadIndent = first ? marks.first?.indent ?? indent : indent
            style.tabStops = (marks.dropFirst().map(\.indent) + [indent]).map { NSTextTab(textAlignment: .left, location: $0) }
            // The line above has its spacing below it too.
            style.paragraphSpacingBefore = first && from > 0 ? before - Self.lineSpacing : 0
            return style
        }
        out.addAttribute(.paragraphStyle, value: style(first: false), range: all)
        out.addAttribute(.paragraphStyle, value: style(first: true), range: out.mutableString.paragraphRange(for: NSRange(location: from, length: 0)))
    }

    /// `text` in UIKit's attributes: SwiftUI's fonts and colors mean nothing to a `UITextView`.
    private func attributed(_ text: AttributedString, _ font: UIFont, _ color: UIColor) -> NSAttributedString {
        let out = NSMutableAttributedString()
        for run in text.runs {
            let intent = run.inlinePresentationIntent ?? []
            var attributes: [NSAttributedString.Key: Any] = [.foregroundColor: run.swiftUI.foregroundColor.map { UIColor($0) } ?? color]
            // Code, or the name of a file (`inlineMarkdown`).
            let code = run.swiftUI.backgroundColor != nil
            let base = code ? self.font(.callout, design: .monospaced) : font
            attributes[.font] = intent.isDisjoint(with: [.stronglyEmphasized, .emphasized]) ? base
                : self.font(base.fontDescriptor, bold: intent.contains(.stronglyEmphasized), italic: intent.contains(.emphasized))
            if code { attributes[.backgroundColor] = Self.tint }
            if intent.contains(.strikethrough) { attributes[.strikethroughStyle] = NSUnderlineStyle.single.rawValue }
            if let link = run.link { attributes[.link] = link }
            out.append(NSAttributedString(string: String(text[run.range].characters), attributes: attributes))
        }
        return out
    }
}

extension MarkdownBlock {
    /// Nothing but text, which `SelectableText` shows with the blocks beside it.
    var isText: Bool {
        switch self {
        case .heading, .paragraph: true
        case let .list(_, _, items): items.allSatisfy { $0.checked == nil && $0.blocks.allSatisfy(\.isText) }
        case .code, .quote, .table, .rule: false
        }
    }

    /// A heading, or a paragraph all in bold, which agents write for one.
    var isTitle: Bool {
        switch self {
        case .heading: true
        case let .paragraph(text):
            ["**", "__"].contains { text.count > 4 && text.hasPrefix($0) && text.hasSuffix($0) && !text.dropFirst(2).dropLast(2).contains($0) }
        case .code, .list, .quote, .table, .rule: false
        }
    }

    /// `blocks` with those of text next to each other together.
    static func pieces(_ blocks: [MarkdownBlock]) -> [[MarkdownBlock]] {
        blocks.reduce(into: []) { pieces, block in
            if block.isText, pieces.last?.last?.isText == true {
                pieces[pieces.count - 1].append(block)
            } else {
                pieces.append([block])
            }
        }
    }
}
