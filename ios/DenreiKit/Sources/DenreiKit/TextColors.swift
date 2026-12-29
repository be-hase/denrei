#if canImport(UIKit)
import SwiftUI
import UIKit

/// Colors for small text and symbols that say how something went, and for what waits for the user.
/// The system's green and red are too light to read on white as small text; `goodText` and `badText`
/// have a contrast of at least 4.5:1 with the backgrounds the app uses, in light and dark. The others
/// are for marks only, with at least 3:1 (an approval card's border, which its hand speaks for, is
/// fainter): text beside one has the color of any other text.
public extension Color {
    /// What waits for the user's answer, and a warning (`WarningLabel`): the mark's shape tells them apart.
    static let attentionMark = adaptive(light: (0.722, 0.51, 0), dark: UIColor(red: 1, green: 0.773, blue: 0.239, alpha: 1))
    /// Behind white text, in light and dark.
    static let attentionBadge = Color(red: 0.722, green: 0.51, blue: 0)
    static let goodText = adaptive(light: (0.07, 0.45, 0.18), dark: .systemGreen)
    static let badText = adaptive(light: (0.78, 0.09, 0.11), dark: UIColor(red: 1, green: 0.47, blue: 0.44, alpha: 1))

    private static func adaptive(light: (Double, Double, Double), dark: UIColor) -> Color {
        Color(uiColor: UIColor { traits in
            traits.userInterfaceStyle == .dark
                ? dark.resolvedColor(with: traits)
                : UIColor(red: light.0, green: light.1, blue: light.2, alpha: 1)
        })
    }
}

/// A warning: a yellow mark, and what it says in the text's own color.
public struct WarningLabel: View {
    private let text: Text

    public init(_ key: LocalizedStringKey) { text = Text(key) }
    public init(verbatim said: String) { text = Text(verbatim: said) }

    public var body: some View {
        Label { text.foregroundStyle(.primary) } icon: {
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Color.attentionMark)
        }
    }
}
#endif
