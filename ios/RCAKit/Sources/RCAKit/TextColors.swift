#if canImport(UIKit)
import SwiftUI
import UIKit

/// Colors for small text and symbols that say how something went. The system's orange, green
/// and red are too light to read on white at these sizes; these have a contrast of at least
/// 4.5:1 with the backgrounds the app uses, in light and dark.
public extension Color {
    static let warningText = adaptive(light: (0.65, 0.32, 0), dark: .systemOrange)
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
#endif
