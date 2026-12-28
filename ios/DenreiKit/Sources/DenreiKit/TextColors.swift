#if canImport(UIKit)
import SwiftUI
import UIKit

/// Colors for small text and symbols that say how something went. The system's orange, green
/// and red are too light to read on white at these sizes; these have a contrast of at least
/// 4.5:1 with the backgrounds the app uses, in light and dark. The orange is for the mark of a
/// warning only (`WarningLabel`): its text has the color of any other text.
public extension Color {
    static let warningMark = adaptive(light: (0.65, 0.32, 0), dark: .systemOrange)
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

/// A warning: an orange mark, and what it says in the text's own color.
public struct WarningLabel: View {
    private let text: Text

    public init(_ key: LocalizedStringKey) { text = Text(key) }
    public init(verbatim said: String) { text = Text(verbatim: said) }

    public var body: some View {
        Label { text.foregroundStyle(.primary) } icon: {
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Color.warningMark)
        }
    }
}
#endif
