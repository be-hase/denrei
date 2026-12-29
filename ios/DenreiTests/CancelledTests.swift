@testable import DenreiKit
import SwiftUI
import Testing
import UIKit
@testable import Denrei

/// An instruction cancelled in the queue, back in the composer on screen.
@Suite(.serialized) @MainActor
struct CancelledTests {
    private static let steps = ##"""
        {"steps": [
          {"mac": {"t": "welcome", "host": {"name": "Desk", "prompt_cancel": true}, "sessions": [{"id": "claude:a", "agent": "claude",
            "cwd": "/src/shop", "surface": "launched", "rc": true, "status": "active", "turn": "running", "title": "クーポン欄の追加",
            "launch": {"id": "l1", "held": "daemon"}}]}},
          {"mac": {"t": "caught_up"}},
          {"mac": {"t": "event", "s": "claude:a", "seq": 1, "at": 1765700001000, "kind": "message.user", "origin": "device",
            "text": "カートにクーポン欄を追加して"}},
          {"do": "send", "s": "claude:a", "text": "テストも追加して", "attachments": ATTACHED, "as": "c1"},
          {"do": "answered", "as": "c1"},
          {"mac": {"t": "event", "s": "claude:a", "seq": 2, "at": 1765700002000, "kind": "prompt.state", "command_id": "{{c1}}",
            "state": "queued", "position": 1}},
          {"do": "write", "s": "claude:a", "text": "WRITTEN"},
          {"do": "cancel", "s": "claude:a", "id": "{{c1}}"},
          {"mac": {"t": "event", "s": "claude:a", "seq": 3, "at": 1765700003000, "kind": "prompt.state", "command_id": "{{c1}}",
            "state": "discarded", "reason": "cancelled", "detail": {"code": "cancelled"}}}]}
        """##

    /// Plays it with `written` in the composer; `then` runs on the session's screen after each step.
    private func play(
        written: String, attached: [String] = [], then: (Int, SessionModel, HostConnection, UIWindow) async throws -> Void
    ) async throws {
        let list = "[" + attached.map { "\"\($0)\"" }.joined(separator: ", ") + "]"
        let run = try ScenarioRun(Self.steps.replacing("ATTACHED", with: list).replacing("WRITTEN", with: written))
        let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.makeKeyAndVisible()
        defer { window.isHidden = true }
        let directory = URL.temporaryDirectory.appending(path: UUID().uuidString)
        let model = AppModel(
            store: HostStore(url: directory.appending(path: "hosts.json"), secrets: MemorySecrets()),
            outbox: Outbox(url: directory.appending(path: "outbox.json")), unpairings: Unpairings(secrets: MemorySecrets()),
            identity: { SoftwareDeviceKeys().deviceKeys }, open: FakeDevice.open)
        let lock = AppLock()
        model.demo([run.host])
        try await run.play { n, _ in
            guard let session = run.host.sessions["claude:a"] else { return }
            if window.rootViewController == nil {
                window.rootViewController = UIHostingController(
                    rootView: NavigationStack { SessionView(host: run.host, session: session) }.environment(model).environment(lock))
            }
            try await then(n, session, run.host, window)
        }
    }

    private func field(in view: UIView) -> UITextView? {
        if let text = view as? UITextView, text.isEditable { return text }
        return view.subviews.lazy.compactMap(field).first
    }

    /// What an input method is still composing isn't lost, or written twice.
    @Test func comesBackWhileJapaneseIsBeingComposed() async throws {
        var composed = false
        try await play(written: "") { n, session, _, window in
            if n == 7 {
                #expect(await eventually { self.field(in: window) != nil })
                let field = try #require(self.field(in: window))
                field.becomeFirstResponder()
                field.insertText("README")
                #expect(await eventually { session.draft == "README" })
                try await Task.sleep(for: .milliseconds(200))
                field.setMarkedText("もなおして", selectedRange: NSRange(location: 5, length: 0))
                #expect(await eventually { session.draft == "READMEもなおして" && field.markedTextRange != nil })
                // SwiftUI's field passes over a change from outside that comes in the same frame as a key.
                try await Task.sleep(for: .milliseconds(200))
                composed = true
            }
            if n == 9 {
                let field = try #require(self.field(in: window))
                #expect(await eventually { field.text == "テストも追加して\nREADMEもなおして" })
                field.unmarkText()
                field.insertText("。")
                #expect(await eventually { session.draft == "テストも追加して\nREADMEもなおして。" })
                #expect(field.text == session.draft)
            }
        }
        #expect(composed)
    }

    /// More images than an instruction takes: all are there, and it can't be sent until some are removed.
    @Test func imagesPastTheMostAreKept() async throws {
        let out = ProcessInfo.processInfo.environment["DENREI_PICTURES"].map { URL(fileURLWithPath: $0) }
        let sent = [Self.picture(.systemOrange), Self.picture(.systemPink)]
        for many in [false, true] {
            try await play(written: "READMEも直して", attached: many ? ["u1", "u2"] : []) { n, session, host, window in
                if n == 3 {
                    let epoch = await ImageCache.shared.epoch(host.host.id)
                    for (id, data) in zip(["u1", "u2"], sent) { await ImageCache.shared.store(data, for: id, host: host.host.id, epoch: epoch) }
                }
                if many, n == 7 {
                    for _ in 0..<5 { session.images.add(Self.picture(.systemTeal)) }
                    #expect(await eventually { session.images.sendable })
                }
                if let out, n == 7 || n == 9 {
                    try await Task.sleep(for: .milliseconds(900))
                    let png = UIGraphicsImageRenderer(bounds: window.bounds).pngData { _ in window.drawHierarchy(in: window.bounds, afterScreenUpdates: true) }
                    try png.write(to: out.appending(path: "\(many ? "images" : "text")-\(n).png"))
                }
                guard many, n == 9, out == nil else { return }
                #expect(session.draft == "テストも追加して\nREADMEも直して")
                #expect(session.images.chips.count == 7 && session.images.tooMany)
                // Those that came back are last, to be uploaded anew.
                #expect(await eventually { session.images.chips.suffix(2).map(\.prepared?.data) == sent })
                #expect(session.images.chips.suffix(2).allSatisfy { $0.uploadedID == nil })
                let composing = Composing(session: session, host: host)
                #expect(!composing.canSend)
                composing.submit()
                #expect(!composing.sending && session.pending.isEmpty)
                session.images.remove(try #require(session.images.chips.first))
                #expect(await eventually { composing.canSend })
            }
        }
    }

    private static func picture(_ color: UIColor) -> Data {
        UIGraphicsImageRenderer(size: CGSize(width: 120, height: 120)).pngData { context in
            color.setFill()
            context.fill(CGRect(x: 0, y: 0, width: 120, height: 120))
        }
    }
}
