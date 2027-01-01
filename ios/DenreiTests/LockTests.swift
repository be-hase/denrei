import DenreiKit
import SwiftUI
import Testing
import UIKit
@testable import Denrei

/// What is being written when the app locks is there the next time.
@Suite(.serialized) @MainActor
final class LockTests {
    private let before = (Settings.shared.appLock, Settings.shared.appLockAfterMinutes)
    private let window: UIWindow

    init() throws {
        window = UIWindow(windowScene: try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first))
        window.makeKeyAndVisible()
    }

    isolated deinit {
        (Settings.shared.appLock, Settings.shared.appLockAfterMinutes) = before
        window.isHidden = true
    }

    private func locks(_ lock: AppLock) {
        (Settings.shared.appLock, Settings.shared.appLockAfterMinutes) = (true, 0)
        lock.didEnterBackground()
        lock.willEnterForeground()
        #expect(lock.locked)
    }

    private func unlocked() -> AppLock {
        Settings.shared.appLock = false
        return AppLock()
    }

    /// A sheet that the lock closes, as the lists' are.
    private struct Opens<Sheet: View>: View {
        @State private var shown = true
        @Environment(AppLock.self) private var lock
        @ViewBuilder let sheet: Sheet

        var body: some View {
            Color.clear.sheet(isPresented: $shown) { sheet }
                .onChange(of: lock.locked) { _, locked in if locked { shown = false } }
        }
    }

    private func show(_ lock: AppLock, _ model: AppModel, @ViewBuilder _ sheet: () -> some View) {
        window.rootViewController = UIHostingController(rootView: Opens(sheet: sheet).environment(lock).environment(model))
    }

    private var sheet: UIView? { window.rootViewController?.presentedViewController?.view }

    private func fields(_ view: UIView?) -> [UIView & UITextInput] {
        guard let view else { return [] }
        return ((view as? UIView & UITextInput).map { [$0] } ?? []) + view.subviews.flatMap(fields)
    }

    private func texts() -> [String] {
        fields(sheet).map { $0.textRange(from: $0.beginningOfDocument, to: $0.endOfDocument).flatMap($0.text) ?? "" }
    }

    private func app() -> AppModel {
        let directory = URL.temporaryDirectory.appending(path: "lock-\(UUID().uuidString)")
        return AppModel(
            store: HostStore(url: directory.appending(path: "hosts.json"), secrets: MemorySecrets()),
            outbox: Outbox(url: directory.appending(path: "outbox.json")), unpairings: Unpairings(secrets: MemorySecrets()),
            identity: { SoftwareDeviceKeys().deviceKeys }, open: { _, hosts, _ in FakeDevice(hosts: hosts) })
    }

    /// By the time that passed, whatever the device's clock was set to in between.
    @Test func itLocksAfterTheTimeThatPassed() {
        let start = ContinuousClock.now
        var passed = Duration.zero
        Settings.shared.appLock = false
        let lock = AppLock(now: { start + passed })
        (Settings.shared.appLock, Settings.shared.appLockAfterMinutes) = (true, 5)
        lock.didEnterBackground()
        passed = .seconds(299)
        lock.willEnterForeground()
        #expect(!lock.locked)
        lock.didEnterBackground()
        passed += .seconds(300)
        lock.willEnterForeground()
        #expect(lock.locked)
        // Started anew, as after the device was: locked from the start.
        #expect(AppLock().locked)
    }

    /// A sheet that nothing closes, such as a diff's.
    @Test func theLockScreenIsOverWhatIsOpen() async throws {
        let scene = try #require(window.windowScene)
        window.rootViewController = UIHostingController(rootView: Color.clear.sheet(isPresented: .constant(true)) { TextField("", text: .constant("")) })
        #expect(await eventually { !self.fields(self.sheet).isEmpty })
        fields(sheet).first?.becomeFirstResponder()
        var passes = false
        Settings.shared.appLock = true
        let lock = AppLock { _ in
            while !passes { try? await Task.sleep(for: .milliseconds(20)) }
            return true
        }
        let cover = SwitcherCover(lock: lock)
        cover.showLock(over: scene)
        let top = try #require(scene.windows.filter { !$0.isHidden }.max { $0.windowLevel < $1.windowLevel })
        #expect(top !== window && top.isKeyWindow && !window.isKeyWindow && top.frame == window.frame)
        #expect(top.hitTest(CGPoint(x: top.bounds.midX, y: top.bounds.maxY - 100), with: nil) != nil)
        #expect(sheet != nil)
        passes = true
        #expect(await eventually { !lock.locked && top.isHidden && self.window.isKeyWindow })
        #expect(sheet != nil)
    }

    @Test func thePairingLinkStays() async throws {
        let (model, lock) = (app(), unlocked())
        show(lock, model) { PairView(initialLink: nil) }
        #expect(await eventually { self.fields(self.sheet).count == 2 })
        let link = try #require(fields(sheet).last)
        link.insertText("denrei://pair?half")
        #expect(await eventually { self.texts().last == "denrei://pair?half" })
        locks(lock)
        #expect(await eventually { self.sheet == nil })
        let next = unlocked()
        show(next, model) { PairView(initialLink: nil) }
        #expect(await eventually { self.texts().last == "denrei://pair?half" })
        // Only once.
        #expect(model.pairingWritten == nil)
    }

    @Test func whatConversationsAreSearchedForStays() async throws {
        let (model, lock, host) = (app(), unlocked(), FakeHosts().connection)
        let form = host.newSession()
        let picker = { NavigationStack { ConversationPicker(form: form) { _, _ in } }.environment(host) }
        show(lock, model) { picker() }
        #expect(await eventually { !self.fields(self.sheet).isEmpty })
        fields(sheet).first?.insertText("クーポン")
        #expect(await eventually { self.texts().first == "クーポン" })
        locks(lock)
        #expect(await eventually { self.sheet == nil })
        #expect(form.searchedConversations == "クーポン")
        show(unlocked(), model) { picker() }
        #expect(await eventually { self.texts().contains("クーポン") })
        #expect(form.searchedConversations == nil)
    }
}
