import AppKit

/// Questions and messages in their own windows, never in a modal run loop.
///
/// `runModal` runs the main run loop in its modal mode until the user answers, and AppKit
/// delivers remote notifications (the APNs token, and every push for the daemon) only in the
/// default mode. A question left open would hold back the token on the first start, and an
/// internet attempt's offer until after its deadline. So an alert's window is shown as an
/// ordinary panel, and its buttons answer here.
enum Alerts {
    /// The open alerts, kept alive until answered.
    private static var open: [ObjectIdentifier: Responder] = [:]

    /// Shows `alert` and returns the button chosen, as `runModal` would
    /// (`.alertFirstButtonReturn` and on).
    static func present(_ alert: NSAlert) async -> NSApplication.ModalResponse {
        alert.layout()
        let window = alert.window
        window.level = .modalPanel
        window.center()
        return await withCheckedContinuation { continuation in
            let responder = Responder(window: window) { response in
                open[ObjectIdentifier(window)] = nil
                continuation.resume(returning: response)
            }
            open[ObjectIdentifier(window)] = responder
            for (i, button) in alert.buttons.enumerated() {
                button.tag = NSApplication.ModalResponse.alertFirstButtonReturn.rawValue + i
                button.target = responder
                button.action = #selector(Responder.chose(_:))
            }
            NSApp.activate()
            window.makeKeyAndOrderFront(nil)
        }
    }

    /// Shows a message with an OK button, and returns at once.
    static func show(_ title: String, _ detail: String, style: NSAlert.Style = .warning) {
        let alert = NSAlert()
        alert.alertStyle = style
        alert.messageText = title
        alert.informativeText = detail
        Task { _ = await present(alert) }
    }

    /// Shows `panel` on its own and returns the folder chosen, or `nil`.
    static func choose(_ panel: NSOpenPanel) async -> URL? {
        NSApp.activate()
        return await withCheckedContinuation { continuation in
            panel.begin { response in
                continuation.resume(returning: response == .OK ? panel.url : nil)
            }
        }
    }

    private final class Responder: NSObject {
        private let window: NSWindow
        private var answer: ((NSApplication.ModalResponse) -> Void)?

        init(window: NSWindow, answer: @escaping (NSApplication.ModalResponse) -> Void) {
            self.window = window
            self.answer = answer
        }

        @objc func chose(_ sender: NSButton) {
            window.orderOut(nil)
            // Once: a second click while the window closes is ignored.
            let answer = self.answer
            self.answer = nil
            answer?(NSApplication.ModalResponse(rawValue: sender.tag))
        }
    }
}
