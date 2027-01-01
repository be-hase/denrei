import SwiftUI
import Testing
@testable import Denrei

@MainActor struct AppearanceTests {
    @Test func aWindowHasTheAppearanceChosen() throws {
        let before = Settings.shared.appearance
        defer {
            Settings.shared.appearance = before
            before.show()
        }
        let scene = try #require(UIApplication.shared.connectedScenes.first as? UIWindowScene)
        for (chosen, style) in [(Appearance.dark, UIUserInterfaceStyle.dark), (.light, .light), (.system, .unspecified)] {
            Settings.shared.appearance = chosen
            let window = UIWindow(windowScene: scene)
            window.rootViewController = UIHostingController(rootView: Text(verbatim: "x").background(WindowAppearance()))
            window.isHidden = false
            window.layoutIfNeeded()
            #expect(window.overrideUserInterfaceStyle == style)
            // One there already, when another is chosen.
            window.overrideUserInterfaceStyle = .dark
            chosen.show()
            #expect(window.overrideUserInterfaceStyle == style)
            window.isHidden = true
        }
    }
}
