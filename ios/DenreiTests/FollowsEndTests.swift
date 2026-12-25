@testable import DenreiKit
import SwiftUI
import Testing
import UIKit
@testable import Denrei

/// What comes at the end of a side chat or a timeline doesn't pull back a reader who scrolled up.
@Suite(.serialized) @MainActor
struct FollowsEndTests {
    @Test func onlyTheReaderLeavesTheEnd() {
        typealias Place = EndFollower.Place
        var f = EndFollower()
        // More at the end, a lot at once: still followed, also halfway through the scroll to it.
        f.moved(from: Place(top: 500, below: 0, height: 1000), to: Place(top: 500, below: 400, height: 1400))
        f.moved(from: Place(top: 500, below: 400, height: 1400), to: Place(top: 700, below: 200, height: 1400))
        #expect(f.follows)
        // A little up is still at the end; further isn't.
        f.moved(from: Place(top: 900, below: 0, height: 1400), to: Place(top: 850, below: 50, height: 1400))
        #expect(f.follows)
        f.moved(from: Place(top: 850, below: 50, height: 1400), to: Place(top: 780, below: 120, height: 1400))
        #expect(!f.follows)
        // Not by what comes, nor by scrolling down short of the end; at the end again.
        f.moved(from: Place(top: 780, below: 120, height: 1400), to: Place(top: 780, below: 320, height: 1600))
        f.moved(from: Place(top: 780, below: 320, height: 1600), to: Place(top: 900, below: 200, height: 1600))
        #expect(!f.follows)
        f.moved(from: Place(top: 900, below: 200, height: 1600), to: Place(top: 1050, below: 50, height: 1600))
        #expect(f.follows)
    }

    private func connected() throws -> (HostConnection, SessionModel) {
        let host = FakeHosts().connection
        host.demo([Data(#"{"t":"welcome","clock":1,"host":{"name":"mac"},"sessions":[{"id":"codex:a","agent":"codex","cwd":"/w","surface":"launched","rc":true,"status":"active","turn":"running","launch":{"id":"k"}}]}"#.utf8),
                   Data(#"{"t":"caught_up"}"#.utf8)], path: .local)
        host.demoAnswer = { _ in try? JSONDecoder().decode(CommandResult.self, from: Data(#"{"t":"result","ok":true}"#.utf8)) }
        return (host, try #require(host.sessions["codex:a"]))
    }

    /// Shows `view` in a window of its own.
    private func show(_ view: some View) throws -> UIWindow {
        let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
        let window = UIWindow(windowScene: scene)
        window.rootViewController = UIHostingController(rootView: view)
        window.makeKeyAndVisible()
        return window
    }

    /// The scroll view with the most to show under `view`, but for text fields.
    private func scrollView(in view: UIView) -> UIScrollView? {
        var found: [UIScrollView] = []
        func look(_ v: UIView) {
            if let s = v as? UIScrollView, !(s is UITextView) { found.append(s) }
            v.subviews.forEach(look)
        }
        look(view)
        return found.max { $0.contentSize.height < $1.contentSize.height }
    }

    /// How far from its end it is: a scroll to it stops short by the padding under it.
    private func below(_ s: UIScrollView) -> CGFloat {
        s.contentSize.height + s.adjustedContentInset.bottom - s.bounds.maxY
    }

    /// Follows `more` at the end of what `view` shows, doesn't once scrolled up, and does for
    /// `own`.
    private func check(_ view: some View, more: (Int) throws -> Void, own: () throws -> Void) async throws {
        let window = try show(view)
        defer { window.isHidden = true }
        #expect(await eventually { scrollView(in: window).map { $0.contentSize.height > 2 * $0.bounds.height && below($0) < 20 } ?? false })
        let scroll = try #require(scrollView(in: window))
        // Laid out and settled at the end.
        try await Task.sleep(for: .milliseconds(800))
        for i in 0..<4 {
            try more(i)
            try await Task.sleep(for: .milliseconds(120))
        }
        #expect(await eventually(.seconds(3)) { below(scroll) < 20 }, "at the end, it goes on there: \(below(scroll))")
        let up = scroll.contentOffset.y - 600
        scroll.setContentOffset(CGPoint(x: 0, y: up), animated: false)
        try await Task.sleep(for: .milliseconds(300))
        for i in 4..<8 {
            try more(i)
            try await Task.sleep(for: .milliseconds(150))
        }
        try await Task.sleep(for: .milliseconds(600))
        #expect(abs(scroll.contentOffset.y - up) < 40, "scrolled up, it stays: moved by \(scroll.contentOffset.y - up)")
        try own()
        #expect(await eventually(.seconds(3)) { below(scroll) < 20 }, "what is sent from here shows: \(below(scroll))")
    }

    @Test func aSideAnswerBeingWritten() async throws {
        let (host, session) = try connected()
        func update(_ id: String, _ state: String, _ more: String) throws {
            session.side.apply(try JSONDecoder().decode(SideUpdate.self, from: Data(#"{"side":"s1","command_id":"\#(id)","state":"\#(state)"\#(more)}"#.utf8)), live: true)
        }
        let long = Array(repeating: "A line of an answer long enough to read.", count: 60).joined(separator: "\\n\\n")
        try update("c1", "asking", #","question":"One?""#)
        try update("c1", "answered", #","answer":"\#(long)""#)
        try update("c2", "asking", #","question":"Two?""#)
        try await check(SideChatSheet(host: host, session: session, vocabulary: [])) { i in
            let text = Array(repeating: "Another line.", count: (i + 1) * 4).joined(separator: "\\n\\n")
            session.side.apply(try JSONDecoder().decode(SidePartial.self, from: Data(#"{"s":"codex:a","side":"s1","command_id":"c2","text":"\#(text)"}"#.utf8)))
        } own: {
            try update("c2", "answered", #","answer":"Done.""#)
            host.ask("Three?", beside: session)
        }
    }

    @Test func aTimeline() async throws {
        let (host, session) = try connected()
        func reply(_ seq: Int) -> Data {
            let text = Array(repeating: "A line of a reply long enough to read.", count: 6).joined(separator: "\\n\\n")
            return Data(#"{"t":"event","s":"codex:a","seq":\#(seq),"at":\#(seq),"kind":"message.assistant","markdown":"\#(text)","final":true}"#.utf8)
        }
        host.demo((1...12).map(reply))
        let directory = URL.temporaryDirectory.appending(path: "follows-end-\(UUID().uuidString)")
        let model = AppModel(
            store: HostStore(url: directory.appending(path: "hosts.json"), secrets: MemorySecrets()),
            outbox: Outbox(url: directory.appending(path: "outbox.json")), unpairings: Unpairings(secrets: MemorySecrets()),
            relay: nil, identity: { SoftwareDeviceKeys().deviceKeys })
        try await check(NavigationStack { SessionView(host: host, session: session) }.environment(model).environment(AppLock())) { i in
            host.demo([reply(20 + i)])
        } own: {
            session.promptHanded(session.promptAttempt(text: "go on", attachments: []))
        }
    }
}

/// Which rows of a long list are always laid out.
@MainActor
struct LaidOutEndTests {
    private func ids(_ range: Range<Int>) -> [String] { range.map(String.init) }

    @Test func theLastRowsAre() {
        #expect(LaidOutEnd().start(of: []) == 0)
        #expect(LaidOutEnd().start(of: ids(0..<12)) == 0)
        #expect(LaidOutEnd().start(of: ids(0..<100)) == 60)
    }

    @Test func itStaysAtItsRowAsMoreCome() {
        let end = LaidOutEnd()
        #expect(end.start(of: ids(0..<100)) == 60)
        #expect(end.start(of: ids(0..<130)) == 60)
        // More before it, as earlier ones are read.
        #expect(end.start(of: ids(-50..<130)) == 110)
        // Too many: the last ones again.
        #expect(end.start(of: ids(0..<361)) == 321)
        #expect(end.start(of: ids(0..<362)) == 321)
        // Its row is gone.
        #expect(end.start(of: ids(1000..<1100)) == 60)
    }
}
