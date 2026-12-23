#if DEBUG
import AppKit
import DenreiControl
import SwiftUI

/// Debug builds only: draws the windows and the menu's items with made-up data into PNG
/// files, and quits (with status 1 if one can't be drawn). `DENREI_DEMO_SCREENS` in the launch environment names the directory:
///
///   DENREI_DEMO_SCREENS=<directory> "denrei for Mac.app/Contents/MacOS/denrei for Mac" -AppleLanguages '(ja)'
///
/// Nothing is put on the screen, no daemon is started or asked, and no setting is read or
/// written. The menu's items are drawn as a list, as the system draws the real menu.
enum Demo {
    static let directory: URL? = {
        guard let out = ProcessInfo.processInfo.environment["DENREI_DEMO_SCREENS"], !out.isEmpty else { return nil }
        return URL(filePath: out, directoryHint: .isDirectory)
    }()

    /// Draws the screens, if asked to. `false`: the app starts as usual.
    static func run() -> Bool {
        guard let directory else { return false }
        NSApplication.shared.setActivationPolicy(.prohibited)
        let link =
            "denrei://pair?v=1&h=k3Jx0Zr8vQm2TnY5&k=BHk2mQ0vWc9LrT7nXe4JpUa1Zs6DfGy8&t=Qw3Er5Ty7Ui9Op1As2Df4Gh6"
        let words = ["orbit", "velvet", "maple", "canyon", "lantern", "thimble"]

        let running = AppModel(paths: nowhere)
        running.demo(
            .running, version: "0.1.0",
            status: DaemonStatus(
                version: "0.1.0", localPath: .up(port: 51820), devices: 2, pairingOpen: false,
                relay: .connected(since: .now)),
            conversations: [
                DeviceConversation(
                    id: "claude:1", agent: "claude", title: "Fix the flaky login test", cwd: "/Users/me/src/my-app",
                    device: "My iPhone", place: .daemon, busy: true),
                DeviceConversation(
                    id: "claude:2", agent: "claude", title: "Write the release notes", cwd: "/Users/me/src/my-app",
                    device: "My iPhone", place: .released, busy: false),
                DeviceConversation(
                    id: "codex:3", agent: "codex", title: nil, cwd: "/Users/me/src/website", device: "My iPhone",
                    place: .shared, busy: false),
                DeviceConversation(
                    id: "claude:4", agent: "claude", title: "Tidy the API docs", cwd: "/Users/me/src/api-server",
                    device: "My iPad", place: .mac, busy: false),
            ])
        let failed = AppModel(paths: nowhere)
        failed.demo(
            .failed(reason: DaemonText.shown("another denrei daemon is already running (lock /Users/me/denrei/daemon.lock)")))
        draw(MenuList { MenuContent() }.environment(running), "01-menu-items", in: directory)
        draw(MenuList { ConversationItems() }.environment(running), "01f-menu-conversations", in: directory)
        draw(MenuList { SettingsItems() }.environment(running), "01c-menu-settings", in: directory)
        draw(MenuList { AboutItems(open: { _ in }) }.environment(running), "01d-menu-about", in: directory)
        let plugins = [
            DaemonStatus.Plugin(
                agent: "claude",
                remove: ["claude plugin uninstall denrei@denrei", "claude plugin marketplace remove denrei"]),
            DaemonStatus.Plugin(
                agent: "codex", remove: ["codex plugin remove denrei@denrei", "codex plugin marketplace remove denrei"]),
        ]
        let localOnly = AppModel(paths: nowhere)
        localOnly.demo(
            .running, version: "0.1.0",
            status: DaemonStatus(
                version: "0.1.0", localPath: .up(port: 56678), devices: 1, pairingOpen: false, relay: .localOnly,
                installedPlugins: plugins))
        draw(MenuList { MenuContent() }.environment(localOnly), "01e-menu-local-only", in: directory)
        draw(MenuList { MenuContent() }.environment(failed), "02-menu-items-daemon-failed", in: directory)
        let attention = AppModel(paths: nowhere)
        attention.demo(
            .running, version: "0.1.0",
            status: DaemonStatus(
                version: "0.1.0", localPath: .up(port: 51820), devices: 2, pairingOpen: true,
                relay: .connected(since: .now), internetNoAddress: true,
                outdated: [.init(device: "My iPad", tooOld: .device), .init(device: "My iPhone", tooOld: .mac)]))
        draw(MenuList { MenuContent() }.environment(attention), "02b-menu-attention", in: directory)
        let external = AppModel(paths: nowhere)
        external.demo(
            .external, version: "0.1.0",
            status: DaemonStatus(version: "0.1.0", localPath: .down, devices: 1, relay: .connecting(reason: "timed out")))
        draw(MenuList { MenuContent() }.environment(external), "02c-menu-external", in: directory)
        let starting = AppModel(paths: nowhere)
        starting.demo(.restarting(at: .now, reason: "exited with status 1"))
        draw(MenuList { MenuContent() }.environment(starting), "02d-menu-restarting", in: directory)

        for (name, step) in [
            ("03-pairing-qr", PairingModel.Step.waiting(link: link, expires: .now.addingTimeInterval(287))),
            ("04-pairing-words", .compare(link: link, name: "My iPhone", model: "iPhone 17 Pro", words: words)),
            ("04b-pairing-waiting", .confirmed(name: "My iPhone", model: "iPhone18,1")),
            ("05-pairing-done", .done(ok: true, message: DaemonText.shown(
                "paired My iPhone", detail: .object(["code": .string("paired"), "name": .string("My iPhone")])))),
            ("06-pairing-expired", .done(ok: false, message: DaemonText.shown(
                "the pairing ticket expired", detail: .object(["code": .string("ticket_expired")])))),
            ("07-pairing-no-daemon", .failed(ControlError.notRunning.localizedDescription)),
        ] {
            let model = AppModel(paths: nowhere)
            model.pairing.demo(step)
            draw(PairingView().environment(model), name, title: String(localized: "Pair a New Device"), in: directory)
        }

        running.devices.demo([
            Device(
                id: "a", name: "My iPhone", model: "iPhone 17 Pro", addedAt: .now.addingTimeInterval(-86_400 * 40),
                lastSeenAt: .now.addingTimeInterval(-180), revoked: false),
            Device(
                id: "b", name: "My iPad", model: "iPad Air", addedAt: .now.addingTimeInterval(-86_400 * 3),
                lastSeenAt: nil, revoked: false),
        ])
        let size = CGSize(width: 620, height: 320)
        draw(DevicesView().environment(running), "08-devices", title: String(localized: "Paired Devices"), size: size, in: directory)
        failed.devices.demo([])
        draw(DevicesView().environment(failed), "09-devices-none", title: String(localized: "Paired Devices"), size: size, in: directory)

        draw(LoginItem.question(), "10-login-question", in: directory)
        draw(CommandLineTool.question(), "11-command-line-tool", in: directory)
        draw(InstalledPlugins.alert(plugins), "11b-installed-plugins", in: directory)
        draw(
            AcknowledgementsView(), "12-acknowledgements", title: String(localized: "Acknowledgements"),
            size: CGSize(width: 640, height: 560), in: directory)
        return true
    }

    /// Paths where nothing is.
    private static var nowhere: DaemonPaths {
        DaemonPaths.resolve(environment: ["DENREI_HOME": "/var/empty/denrei-demo"])
    }

    private static func draw(
        _ view: some View, _ name: String, title: String? = nil, size: CGSize? = nil, in directory: URL
    ) {
        let host = NSHostingView(rootView: view)
        let window = NSWindow(
            contentRect: CGRect(origin: .zero, size: size ?? host.fittingSize),
            styleMask: title == nil ? [.borderless] : [.titled, .closable, .miniaturizable], backing: .buffered,
            defer: false)
        window.isReleasedWhenClosed = false
        window.title = title ?? ""
        window.contentView = host
        save(window, name, in: directory)
    }

    private static func draw(_ alert: NSAlert, _ name: String, in directory: URL) {
        alert.layout()
        save(alert.window, name, in: directory)
    }

    /// The window's frame and contents, drawn without it ever being on the screen.
    private static func save(_ window: NSWindow, _ name: String, in directory: URL) {
        // DENREI_DEMO_DARK=1 draws them dark.
        let dark = ProcessInfo.processInfo.environment["DENREI_DEMO_DARK"] == "1"
        window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        RunLoop.main.run(until: .now.addingTimeInterval(0.5))
        guard let frame = window.contentView?.superview ?? window.contentView else { fail(name) }
        frame.layoutSubtreeIfNeeded()
        let size = frame.bounds.size
        guard let image = NSBitmapImageRep(
            bitmapDataPlanes: nil, pixelsWide: Int(size.width * 2), pixelsHigh: Int(size.height * 2), bitsPerSample: 8,
            samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)
        else { fail(name) }
        image.size = size
        frame.cacheDisplay(in: frame.bounds, to: image)
        guard let png = image.representation(using: .png, properties: [:]) else { fail(name) }
        do {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
            try png.write(to: directory.appending(path: "\(name).png"))
        } catch {
            fail("\(name): \(error)")
        }
    }

    private static func fail(_ what: String) -> Never {
        print("cannot draw \(what)")
        exit(1)
    }
}

/// A menu's items, one below the other; a submenu shows as a pop-up button.
private struct MenuList<Items: View>: View {
    @ViewBuilder let items: Items

    var body: some View {
        VStack(alignment: .leading, spacing: 6) { items }
            .buttonStyle(.plain)
            .toggleStyle(.checkbox)
            .padding(12)
            .frame(width: 330, alignment: .leading)
            .background(Color(nsColor: .windowBackgroundColor))
    }
}
#endif
