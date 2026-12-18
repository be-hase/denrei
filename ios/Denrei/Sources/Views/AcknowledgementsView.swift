import SwiftUI
import UIKit

/// The licenses of denrei and of the code the app is built from: the app's
/// ThirdPartyNotices.txt, which scripts/third-party-notices.py writes.
struct AcknowledgementsView: View {
    var body: some View {
        Group {
            if let text = Self.notices {
                NoticesText(text: text)
                    .ignoresSafeArea(edges: .bottom)
            } else {
                ContentUnavailableView("The licenses are missing from this build.", systemImage: "doc.text")
            }
        }
        .navigationTitle("Acknowledgements")
        .navigationBarTitleDisplayMode(.inline)
    }

    static var notices: String? {
        guard let url = Bundle.main.url(forResource: "ThirdPartyNotices", withExtension: "txt") else { return nil }
        return try? String(contentsOf: url, encoding: .utf8)
    }
}

/// A long text, scrolled and selectable, in the reader's text size: a text view lays out only
/// what it shows.
private struct NoticesText: UIViewRepresentable {
    let text: String

    func makeUIView(context: Context) -> UITextView {
        let view = UITextView()
        view.isEditable = false
        view.isSelectable = true
        view.backgroundColor = .systemBackground
        view.textColor = .label
        view.font = .preferredFont(forTextStyle: .footnote)
        view.adjustsFontForContentSizeCategory = true
        view.textContainerInset = UIEdgeInsets(top: 12, left: 12, bottom: 12, right: 12)
        view.dataDetectorTypes = []
        view.text = text
        return view
    }

    func updateUIView(_ view: UITextView, context: Context) {}
}
