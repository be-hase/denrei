import SwiftUI

/// How the app looks: as the device does, or always light or dark.
enum Appearance: String, CaseIterable {
    case system, light, dark

    var style: UIUserInterfaceStyle {
        switch self {
        case .system: .unspecified
        case .light: .light
        case .dark: .dark
        }
    }

    /// For the windows there are. Those made later take it as they are made.
    @MainActor func show() {
        for case let scene as UIWindowScene in UIApplication.shared.connectedScenes {
            for window in scene.windows { window.overrideUserInterfaceStyle = style }
        }
    }
}

/// Gives the window it is in the appearance chosen, before the window is first drawn. It is the window's,
/// so that sheets, alerts and menus have it too.
struct WindowAppearance: UIViewRepresentable {
    func makeUIView(context: Context) -> UIView { Probe() }

    func updateUIView(_ view: UIView, context: Context) {}

    private final class Probe: UIView {
        override func willMove(toWindow window: UIWindow?) {
            super.willMove(toWindow: window)
            window?.overrideUserInterfaceStyle = Settings.shared.appearance.style
        }
    }
}
