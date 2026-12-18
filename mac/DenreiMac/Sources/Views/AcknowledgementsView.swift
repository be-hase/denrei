import AppKit
import SwiftUI

/// The licenses of denrei and of the code its bundled `denrei` is built from: the app's
/// ThirdPartyNotices.txt, which scripts/third-party-notices.py writes.
struct AcknowledgementsView: View {
    var body: some View {
        Group {
            if let text = Self.notices {
                NoticesText(text: text)
            } else {
                ContentUnavailableView("The licenses are missing from this build.", systemImage: "doc.text")
            }
        }
        .frame(minWidth: 480, minHeight: 320)
    }

    static var notices: String? {
        guard let url = Bundle.main.url(forResource: "ThirdPartyNotices", withExtension: "txt") else { return nil }
        return try? String(contentsOf: url, encoding: .utf8)
    }
}

/// A long text, scrolled and selectable: a text view lays out only what it shows.
private struct NoticesText: NSViewRepresentable {
    let text: String

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        guard let view = scroll.documentView as? NSTextView else { return scroll }
        view.isEditable = false
        view.isSelectable = true
        view.isRichText = false
        view.textContainerInset = NSSize(width: 12, height: 12)
        view.font = .monospacedSystemFont(ofSize: NSFont.smallSystemFontSize, weight: .regular)
        view.textColor = .textColor
        view.string = text
        view.setAccessibilityLabel(String(localized: "Acknowledgements"))
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {}
}
