import AppKit
import Observation
import ServiceManagement

/// Opening at login, with `SMAppService.mainApp`.
@Observable final class LoginItem {
    private(set) var status: SMAppService.Status = SMAppService.mainApp.status

    static let askedKey = "RCAAskedAboutLoginItem"

    var isEnabled: Bool { status == .enabled || status == .requiresApproval }

    func refresh() {
        status = SMAppService.mainApp.status
    }

    func set(_ enabled: Bool) {
        do {
            if enabled {
                try SMAppService.mainApp.register()
            } else {
                try SMAppService.mainApp.unregister()
            }
        } catch {
            refresh()
            Alerts.show(
                String(localized: "Open at Login couldn't be changed"),
                error.localizedDescription)
            return
        }
        refresh()
        if status == .requiresApproval {
            let alert = NSAlert()
            alert.messageText = String(localized: "Allow RCA for Mac in System Settings")
            alert.informativeText = String(
                localized: "macOS asks you to allow RCA for Mac to open at login, in Login Items.")
            alert.addButton(withTitle: String(localized: "Open System Settings"))
            alert.addButton(withTitle: String(localized: "Later"))
            NSApp.activate()
            if alert.runModal() == .alertFirstButtonReturn {
                SMAppService.openSystemSettingsLoginItems()
            }
        }
    }

    /// On the first start, asks whether to open at login.
    func askOnce() {
        let defaults = UserDefaults.standard
        guard !defaults.bool(forKey: Self.askedKey) else { return }
        defaults.set(true, forKey: Self.askedKey)
        guard status != .enabled else { return }
        let alert = NSAlert()
        alert.messageText = String(localized: "Open RCA for Mac at login?")
        alert.informativeText = String(
            localized:
                "RCA for Mac runs the rca daemon. Your iPhone and iPad can reach this Mac only while it runs. You can change this later in its menu.")
        alert.addButton(withTitle: String(localized: "Open at Login"))
        alert.addButton(withTitle: String(localized: "Not Now"))
        NSApp.activate()
        if alert.runModal() == .alertFirstButtonReturn {
            set(true)
        }
    }
}

enum Alerts {
    static func show(_ title: String, _ detail: String, style: NSAlert.Style = .warning) {
        let alert = NSAlert()
        alert.alertStyle = style
        alert.messageText = title
        alert.informativeText = detail
        NSApp.activate()
        alert.runModal()
    }
}
